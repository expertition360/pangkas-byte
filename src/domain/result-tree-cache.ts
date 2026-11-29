/**
 * Bounded cache for immutable per-folder result-tree pages.
 *
 * Retention is split so payload eviction can never make a valid composition
 * loop:
 * - `maxRows`/`maxBytes` cap evictable child-page payloads.
 * - Folder child counts and reveal positions live in a small metadata budget
 *   (`metadataMaxBytes`, default 2 MiB), so losing a page payload does not
 *   discard the sparse expansion shape needed to place logical offsets.
 * - At most `MAX_RETAINED_SELECTION_SCOPES` selection scopes are retained, and
 *   each identity/key is counted once. Retained identity, summaries, and
 *   statuses are capped by `selectionMaxBytes` (default 2 MiB): statuses are
 *   evicted oldest-first within and across scopes, whole scopes are dropped
 *   when only their context remains over budget, and an identity larger than
 *   the budget is simply not retained. Active operations still complete from
 *   their per-request working maps when nothing is resident.
 * - One composition also keeps its own working maps, so a request never
 *   fetches the same reveal, folder count, page, or status twice even when the
 *   resident budget evicts it immediately. Working memory is bounded by the
 *   requested window plus one metadata page per expanded folder (metadata page
 *   rows are discarded; only the count is kept).
 *
 * Invalid numeric budgets are rejected up front with a RangeError. A valid
 * budget smaller than one page still composes windows: the just-fetched page
 * is used through the request's working map even though it is not resident.
 */

import {
  compareResultTreeSiblingNames,
  type ResultFilter,
  type ResultSelection,
  type ResultSelectionSummary,
  type ResultTreeChildPage,
  type ResultTreeChildRow,
  type ResultTreeChildrenQuery,
  type ResultTreeQuery,
  type ResultTreeReveal,
  type ResultTreeRevealQuery,
  type ResultTreeRow,
  type ResultTreeSelectionState,
  type ResultTreeSelectionStatus,
  type ResultTreeSelectionView,
  type ResultTreeWindow,
} from './result-model'
import { RESULTS_PAGE_SIZE } from './results-window'

const PAGE_SIZE = RESULTS_PAGE_SIZE
const DEFAULT_MAX_ROWS = 4_000
const DEFAULT_MAX_BYTES = 8 * 1024 * 1024
const DEFAULT_METADATA_MAX_BYTES = 2 * 1024 * 1024
const DEFAULT_SELECTION_MAX_BYTES = 2 * 1024 * 1024
const MAX_PREFETCH_QUEUE = 64
const PREFETCH_PLAN_ROUNDS = 6
const MAX_COMPOSE_ROUNDS = 256
const MAX_RETAINED_SELECTION_SCOPES = 4
const DISPOSED_MESSAGE = 'Result tree cache session was disposed.'
const PREFETCH_DROPPED_MESSAGE =
  'Result tree cache background request was dropped.'

export type ResultTreeCachePriority = 'foreground' | 'background'

export interface ResultTreeCacheSource {
  readonly rootPath: string
  childrenPage(query: ResultTreeChildrenQuery): Promise<ResultTreeChildPage>
  reveal(query: ResultTreeRevealQuery): Promise<ResultTreeReveal>
  selection(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): Promise<ResultTreeSelectionView>
  /**
   * Optional status-only read for per-path selection deltas. Production
   * native and worker sources provide it; older sources fall back to the full
   * selection view.
   */
  selectionStatuses?(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): Promise<ResultTreeSelectionStatus[]>
}

export interface ResultTreeCacheOptions {
  /** Maximum resident child rows across all cached pages. Default 4000. */
  maxRows?: number
  /** Maximum estimated resident page bytes. Default 8 MiB. */
  maxBytes?: number
  /**
   * Maximum retained bytes for expansion metadata (folder child counts and
   * reveal positions). Default 2 MiB. Selection scopes are counted separately.
   */
  metadataMaxBytes?: number
  /**
   * Maximum retained bytes for selection identity, summaries, and statuses.
   * Default 2 MiB. Exceeding it evicts statuses oldest-first, then whole
   * scopes; a selection whose identity alone exceeds the budget is not
   * retained and is refetched per request instead of being rejected.
   */
  selectionMaxBytes?: number
  /** Concurrent background prefetch requests. Default 2. */
  prefetchConcurrency?: number
  /** Concurrent foreground requests. Default 4. */
  foregroundConcurrency?: number
}

export interface ResultTreeCacheStats {
  /** Resident page rows only. */
  residentRows: number
  /** Total retained bytes: pages + metadata + selection scopes. */
  residentBytes: number
  /** Retained page payload bytes. */
  payloadBytes: number
  /** Retained folder-count and reveal metadata bytes. */
  metadataBytes: number
  /** Retained selection identity and status bytes (bounded scope count). */
  selectionContextBytes: number
  /** Retained selection status entries across all scopes. */
  selectionStatuses: number
  /** Status entries evicted by the selection budget. */
  selectionStatusEvictions: number
  /** Whole selection scopes dropped by the scope/byte budget. */
  selectionScopeEvictions: number
  pageHits: number
  pageMisses: number
  revealHits: number
  revealMisses: number
  selectionHits: number
  selectionMisses: number
  /** Status-only reads that used the optional source method. */
  selectionStatusHits: number
  selectionStatusMisses: number
  prefetchEnqueued: number
  prefetchStarted: number
  prefetchDropped: number
  inflightDeduped: number
  evictions: number
  disposed: boolean
}

export interface ResultTreeCacheSession {
  childrenPage(query: ResultTreeChildrenQuery): Promise<ResultTreeChildPage>
  reveal(query: ResultTreeRevealQuery): Promise<ResultTreeReveal>
  treeSelection(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): Promise<ResultTreeSelectionView>
  treeWindow(query: ResultTreeQuery): Promise<ResultTreeWindow>
  /** Synchronous composition using cached data only. Null on any miss. */
  peekTreeWindow(query: ResultTreeQuery): ResultTreeWindow | null
  /** Low-priority warmup. Never blocks or rejects the caller. */
  prefetchChildren(queries: ReadonlyArray<ResultTreeChildrenQuery>): void
  prefetchTreeWindow(query: ResultTreeQuery): void
  stats(): ResultTreeCacheStats
  dispose(): void
}

interface BudgetSlot {
  rows: number
  bytes: number
}

/**
 * Shared node/byte budget. Tables register an evictor so the globally
 * least-recently-used entry can be dropped from whichever table owns it.
 */
class ResidentBudget {
  private readonly slots = new Map<string, BudgetSlot>()
  private readonly evictors = new Map<string, (key: string) => void>()
  private rowCount = 0
  private byteCount = 0
  private evictionCount = 0

  constructor(
    private readonly maxRows: number,
    private readonly maxBytes: number,
  ) {}

  register(table: string, evict: (key: string) => void): void {
    this.evictors.set(table, evict)
  }

  touch(table: string, key: string): void {
    const namespaced = `${table}\u0000${key}`
    const slot = this.slots.get(namespaced)
    if (slot === undefined) return
    this.slots.delete(namespaced)
    this.slots.set(namespaced, slot)
  }

  put(table: string, key: string, rows: number, bytes: number): void {
    const namespaced = `${table}\u0000${key}`
    const previous = this.slots.get(namespaced)
    if (previous !== undefined) {
      this.rowCount -= previous.rows
      this.byteCount -= previous.bytes
      this.slots.delete(namespaced)
    }
    this.slots.set(namespaced, { rows, bytes })
    this.rowCount += rows
    this.byteCount += bytes
    this.evict()
  }

  drop(table: string, key: string): void {
    const namespaced = `${table}\u0000${key}`
    const previous = this.slots.get(namespaced)
    if (previous === undefined) return
    this.slots.delete(namespaced)
    this.rowCount -= previous.rows
    this.byteCount -= previous.bytes
  }

  clear(): void {
    this.slots.clear()
    this.rowCount = 0
    this.byteCount = 0
  }

  get residentRows(): number {
    return this.rowCount
  }

  get residentBytes(): number {
    return this.byteCount
  }

  get evictions(): number {
    return this.evictionCount
  }

  private evict(): void {
    while (
      (this.rowCount > this.maxRows || this.byteCount > this.maxBytes) &&
      this.slots.size > 0
    ) {
      const oldest = this.slots.keys().next().value
      if (oldest === undefined) return
      const separator = oldest.indexOf('\u0000')
      const table = oldest.slice(0, separator)
      const key = oldest.slice(separator + 1)
      const slot = this.slots.get(oldest)
      this.slots.delete(oldest)
      if (slot !== undefined) {
        this.rowCount -= slot.rows
        this.byteCount -= slot.bytes
      }
      this.evictors.get(table)?.(key)
      this.evictionCount += 1
    }
  }
}

class BoundedTable<T> {
  private readonly entries = new Map<string, T>()

  constructor(
    private readonly table: string,
    private readonly budget: ResidentBudget,
    private readonly measure: (value: T, key: string) => BudgetSlot,
  ) {
    budget.register(table, (key) => this.remove(key))
  }

  get(key: string): T | undefined {
    const value = this.entries.get(key)
    if (value === undefined) return undefined
    this.budget.touch(this.table, key)
    return value
  }

  set(key: string, value: T): void {
    if (this.entries.has(key)) {
      this.entries.delete(key)
      this.budget.drop(this.table, key)
    }
    this.entries.set(key, value)
    const size = this.measure(value, key)
    this.budget.put(this.table, key, size.rows, size.bytes)
  }

  remove(key: string): void {
    if (this.entries.delete(key)) this.budget.drop(this.table, key)
  }

  clear(): void {
    this.entries.clear()
  }
}

interface SchedulerJob {
  run: () => Promise<void>
  cancel: (error: Error) => void
}

interface InflightEntry<T> {
  promise: Promise<T>
  started: () => boolean
  dropped: () => boolean
  promote: () => void
}

class RequestScheduler {
  private readonly foregroundQueue: SchedulerJob[] = []
  private readonly backgroundQueue: SchedulerJob[] = []
  private foregroundActive = 0
  private backgroundActive = 0
  private foregroundReservations = 0
  private stopped = false

  constructor(
    private readonly foregroundLimit: number,
    private readonly backgroundLimit: number,
    private readonly maxQueuedBackground: number,
    private readonly onBackgroundStart: () => void,
    private readonly onBackgroundDrop: () => void,
  ) {}

  get queuedBackground(): number {
    return this.backgroundQueue.length
  }

  enqueue(job: SchedulerJob, priority: ResultTreeCachePriority): void {
    if (this.stopped) {
      job.cancel(new Error(DISPOSED_MESSAGE))
      return
    }
    if (
      priority === 'background' &&
      this.backgroundQueue.length >= this.maxQueuedBackground
    ) {
      this.onBackgroundDrop()
      job.cancel(new Error(PREFETCH_DROPPED_MESSAGE))
      return
    }
    if (priority === 'foreground') this.foregroundQueue.push(job)
    else this.backgroundQueue.push(job)
    this.pump()
  }

  /** Move a still-queued background job in front of queued foreground work. */
  promote(job: SchedulerJob): void {
    if (this.stopped) return
    const index = this.backgroundQueue.indexOf(job)
    if (index < 0) return
    this.backgroundQueue.splice(index, 1)
    this.foregroundQueue.unshift(job)
    this.pump()
  }

  /**
   * Hold background starts for one logical foreground composition. The
   * scheduler tracks individual jobs, so a compose that awaits several rounds
   * would otherwise drain its queue between rounds and let prefetch work
   * start ahead of the next foreground round. The returned release is
   * idempotent and always resumes background progress.
   */
  reserveForegroundCompose(): () => void {
    if (this.stopped) return () => {}
    this.foregroundReservations += 1
    let released = false
    return () => {
      if (released) return
      released = true
      this.foregroundReservations = Math.max(0, this.foregroundReservations - 1)
      this.pump()
    }
  }

  stop(): void {
    this.stopped = true
    for (const job of this.foregroundQueue.splice(0)) {
      job.cancel(new Error(DISPOSED_MESSAGE))
    }
    for (const job of this.backgroundQueue.splice(0)) {
      job.cancel(new Error(PREFETCH_DROPPED_MESSAGE))
    }
  }

  private pump(): void {
    while (
      !this.stopped &&
      this.foregroundActive < this.foregroundLimit &&
      this.foregroundQueue.length > 0
    ) {
      const job = this.foregroundQueue.shift()
      if (job === undefined) break
      this.start(job, true)
    }
    while (
      !this.stopped &&
      this.foregroundReservations === 0 &&
      this.foregroundActive === 0 &&
      this.foregroundQueue.length === 0 &&
      this.backgroundActive < this.backgroundLimit &&
      this.backgroundQueue.length > 0
    ) {
      const job = this.backgroundQueue.shift()
      if (job === undefined) break
      this.start(job, false)
    }
  }

  private start(job: SchedulerJob, foreground: boolean): void {
    if (foreground) this.foregroundActive += 1
    else {
      this.backgroundActive += 1
      this.onBackgroundStart()
    }
    void job.run().finally(() => {
      if (foreground) this.foregroundActive -= 1
      else this.backgroundActive -= 1
      this.pump()
    })
  }
}

function createInflightEntry<T>(
  task: () => Promise<T>,
  priority: ResultTreeCachePriority,
  scheduler: RequestScheduler,
): InflightEntry<T> {
  let started = false
  let dropped = false
  let settle: (value: T) => void = () => {}
  let fail: (error: Error) => void = () => {}
  const promise = new Promise<T>((resolve, reject) => {
    settle = resolve
    fail = reject
  })
  const job: SchedulerJob = {
    run: () => {
      if (started) return Promise.resolve()
      started = true
      return task().then(settle, (error) => {
        fail(error instanceof Error ? error : new Error(String(error)))
      })
    },
    cancel: (error) => {
      dropped = true
      fail(error)
    },
  }
  scheduler.enqueue(job, priority)
  return {
    promise,
    started: () => started,
    dropped: () => dropped,
    promote: () => scheduler.promote(job),
  }
}

type CacheMiss =
  | { kind: 'reveal'; query: ResultTreeRevealQuery }
  | { kind: 'folder'; filter: ResultFilter; parentPath: string }
  | { kind: 'page'; query: ResultTreeChildrenQuery }
  | {
      kind: 'selection-status'
      selection: ResultSelection
      paths: string[]
    }

type ComputeResult =
  | { status: 'ready'; window: ResultTreeWindow }
  | { status: 'miss'; missing: CacheMiss[] }

interface ExpansionNode {
  path: string
  parentPath: string | null
  relativeIndex: number
  childCount: number
  contribution: number
  children: ExpansionNode[]
  childrenByIndex: Map<number, ExpansionNode>
  prefixExtras: number[]
}

/**
 * Per-request working data. A request that has fetched an item never fetches
 * it again even if the resident budget immediately evicts it.
 */
interface WindowWorking {
  reveals: Map<string, ResultTreeReveal>
  totals: Map<string, number>
  pages: Map<string, ResultTreeChildPage>
  statuses: Map<string, ResultTreeSelectionStatus>
  summary: ResultSelectionSummary | null
}

interface SelectionScope {
  id: number
  identity: string
  summary: ResultSelectionSummary | null
  statuses: Map<string, ResultTreeSelectionStatus>
}

interface WindowLookups {
  reveal(query: ResultTreeRevealQuery): ResultTreeReveal | undefined
  folderTotal(filter: ResultFilter, parentPath: string): number | undefined
  page(query: ResultTreeChildrenQuery): ResultTreeChildPage | undefined
  status(identity: string, path: string): ResultTreeSelectionStatus | undefined
  summary(identity: string): ResultSelectionSummary | undefined
}

function estimatePageBytes(page: ResultTreeChildPage): BudgetSlot {
  let bytes = 64
  for (const row of page.rows) {
    bytes += 280 + 2 * (row.path.length + row.name.length + row.reason.length)
  }
  return { rows: page.rows.length, bytes }
}

function estimateRevealBytes(reveal: ResultTreeReveal): BudgetSlot {
  let bytes = 64 + 2 * reveal.path.length
  for (const ancestor of reveal.ancestorPaths) bytes += 2 * ancestor.length
  return { rows: 0, bytes }
}

function estimateStatusBytes(status: ResultTreeSelectionStatus): BudgetSlot {
  return {
    rows: 0,
    bytes:
      64 +
      2 *
        (status.path.length +
          (status.includedByPath?.length ?? 0) +
          (status.includedByName?.length ?? 0)),
  }
}

function estimateSummaryBytes(summary: ResultSelectionSummary): BudgetSlot {
  return { rows: 0, bytes: summary.selectedCount > 0 ? 128 : 64 }
}

function estimateTotalBytes(key: string): BudgetSlot {
  return { rows: 0, bytes: 80 + 2 * key.length }
}

function selectionIdentity(selection: ResultSelection): string {
  return JSON.stringify([
    selection.matchingFilters,
    selection.includedPaths,
    selection.excludedPaths,
  ])
}

function revealKey(query: ResultTreeRevealQuery): string {
  return `${query.filter}\u0000${query.path}`
}

function totalKey(filter: ResultFilter, parentPath: string): string {
  return `${filter}\u0000${parentPath}`
}

function unselectedStatus(path: string): ResultTreeSelectionStatus {
  return {
    path,
    state: 'unselected',
    includedByPath: null,
    includedByName: null,
  }
}

function pageCountFor(total: number): number {
  return Math.max(1, Math.ceil(total / PAGE_SIZE))
}

function clampPageIndex(pageIndex: number, total: number): number {
  const requested = Number.isSafeInteger(pageIndex) ? Math.max(0, pageIndex) : 0
  return Math.min(requested, pageCountFor(total) - 1)
}

export function createResultTreeCacheSession(
  source: ResultTreeCacheSource,
  options: ResultTreeCacheOptions = {},
): ResultTreeCacheSession {
  const maxRows = options.maxRows ?? DEFAULT_MAX_ROWS
  const maxBytes = options.maxBytes ?? DEFAULT_MAX_BYTES
  const metadataMaxBytes =
    options.metadataMaxBytes ?? DEFAULT_METADATA_MAX_BYTES
  const selectionMaxBytes =
    options.selectionMaxBytes ?? DEFAULT_SELECTION_MAX_BYTES
  if (!Number.isSafeInteger(maxRows) || maxRows < 1) {
    throw new RangeError(
      'Result tree cache maxRows must be a positive safe integer.',
    )
  }
  if (!Number.isFinite(maxBytes) || maxBytes < 1) {
    throw new RangeError('Result tree cache maxBytes must be positive.')
  }
  if (!Number.isFinite(metadataMaxBytes) || metadataMaxBytes < 1) {
    throw new RangeError('Result tree cache metadataMaxBytes must be positive.')
  }
  if (!Number.isFinite(selectionMaxBytes) || selectionMaxBytes < 1) {
    throw new RangeError(
      'Result tree cache selectionMaxBytes must be positive.',
    )
  }

  const rootPath = source.rootPath
  const payloadBudget = new ResidentBudget(maxRows, maxBytes)
  const metadataBudget = new ResidentBudget(
    Number.MAX_SAFE_INTEGER,
    metadataMaxBytes,
  )
  const pages = new BoundedTable<ResultTreeChildPage>(
    'page',
    payloadBudget,
    estimatePageBytes,
  )
  const folderTotals = new BoundedTable<number>(
    'total',
    metadataBudget,
    (_value, key) => estimateTotalBytes(key),
  )
  const reveals = new BoundedTable<ResultTreeReveal>(
    'reveal',
    metadataBudget,
    estimateRevealBytes,
  )
  const selectionScopes = new Map<number, SelectionScope>()
  const scopeIdByIdentity = new Map<string, number>()
  const scopeOrder: number[] = []
  let nextScopeId = 1
  let selectionContextBytes = 0
  const counters = {
    pageHits: 0,
    pageMisses: 0,
    revealHits: 0,
    revealMisses: 0,
    selectionHits: 0,
    selectionMisses: 0,
    selectionStatusHits: 0,
    selectionStatusMisses: 0,
    prefetchEnqueued: 0,
    prefetchStarted: 0,
    prefetchDropped: 0,
    inflightDeduped: 0,
    selectionStatusEvictions: 0,
    selectionScopeEvictions: 0,
  }
  const scheduler = new RequestScheduler(
    Math.max(1, options.foregroundConcurrency ?? 4),
    Math.max(1, options.prefetchConcurrency ?? 2),
    MAX_PREFETCH_QUEUE,
    () => {
      counters.prefetchStarted += 1
    },
    () => {
      counters.prefetchDropped += 1
    },
  )
  const pageInflight = new Map<string, InflightEntry<ResultTreeChildPage>>()
  const revealInflight = new Map<string, InflightEntry<ResultTreeReveal>>()
  const selectionInflight = new Map<
    string,
    InflightEntry<ResultTreeSelectionView>
  >()
  const selectionStatusesInflight = new Map<
    string,
    InflightEntry<ResultTreeSelectionStatus[]>
  >()
  let generation = 0
  let disposed = false

  function ensureOpen(): void {
    if (disposed) throw new Error(DISPOSED_MESSAGE)
  }

  function pageCacheKey(query: ResultTreeChildrenQuery): string {
    return `${query.filter}\u0000${query.parentPath}\u0000${query.sort ?? 'bytesDescNameAsc'}\u0000${query.pageIndex}`
  }

  function createWorking(): WindowWorking {
    return {
      reveals: new Map(),
      totals: new Map(),
      pages: new Map(),
      statuses: new Map(),
      summary: null,
    }
  }

  function normalizeExpandedPaths(paths: ReadonlyArray<string>): string[] {
    const unique = new Set<string>()
    for (const path of paths) {
      if (path !== rootPath) unique.add(path)
    }
    return [...unique].sort(compareResultTreeSiblingNames)
  }

  function identityBytes(identity: string): number {
    return 64 + 2 * identity.length
  }

  function touchScope(id: number): void {
    const index = scopeOrder.indexOf(id)
    if (index < 0) return
    scopeOrder.splice(index, 1)
    scopeOrder.push(id)
  }

  function dropScope(id: number): void {
    const scope = selectionScopes.get(id)
    if (scope === undefined) return
    selectionScopes.delete(id)
    scopeIdByIdentity.delete(scope.identity)
    selectionContextBytes -= identityBytes(scope.identity)
    if (scope.summary !== null) {
      selectionContextBytes -= estimateSummaryBytes(scope.summary).bytes
    }
    for (const status of scope.statuses.values()) {
      selectionContextBytes -= estimateStatusBytes(status).bytes
    }
    const index = scopeOrder.indexOf(id)
    if (index >= 0) scopeOrder.splice(index, 1)
    counters.selectionScopeEvictions += 1
  }

  /**
   * Bound retained selection bytes. The oldest scope's statuses go first;
   * empty non-active scopes and then whole old scopes are dropped before the
   * active window's statuses. This never limits a valid operation: callers
   * always compose from per-request working state when nothing is resident.
   */
  function evictSelection(): void {
    while (scopeOrder.length > MAX_RETAINED_SELECTION_SCOPES) {
      const oldest = scopeOrder[0]
      if (oldest === undefined) break
      dropScope(oldest)
    }
    while (selectionContextBytes > selectionMaxBytes && scopeOrder.length > 0) {
      const active = scopeOrder[scopeOrder.length - 1]
      let changed = false
      for (const id of scopeOrder) {
        if (id === active) continue
        const scope = selectionScopes.get(id)
        if (scope !== undefined && scope.statuses.size === 0) {
          dropScope(id)
          changed = true
          break
        }
      }
      if (changed) continue
      let evictedStatus = false
      for (const id of scopeOrder) {
        const scope = selectionScopes.get(id)
        if (scope === undefined || scope.statuses.size === 0) continue
        const oldestPath = scope.statuses.keys().next().value
        if (oldestPath === undefined) break
        const status = scope.statuses.get(oldestPath)
        scope.statuses.delete(oldestPath)
        if (status !== undefined) {
          selectionContextBytes -= estimateStatusBytes(status).bytes
          counters.selectionStatusEvictions += 1
        }
        evictedStatus = true
        break
      }
      if (evictedStatus) continue
      const oldest = scopeOrder[0]
      if (oldest === undefined) break
      dropScope(oldest)
    }
    if (selectionContextBytes > selectionMaxBytes) {
      const only = scopeOrder[0]
      if (only !== undefined) dropScope(only)
    }
  }

  function ensureScope(identity: string): SelectionScope | null {
    const existing = scopeIdByIdentity.get(identity)
    if (existing !== undefined) {
      const scope = selectionScopes.get(existing)
      if (scope !== undefined) {
        touchScope(existing)
        return scope
      }
      scopeIdByIdentity.delete(identity)
    }
    if (identityBytes(identity) > selectionMaxBytes) return null
    const id = nextScopeId
    nextScopeId += 1
    const scope: SelectionScope = {
      id,
      identity,
      summary: null,
      statuses: new Map(),
    }
    selectionScopes.set(id, scope)
    scopeIdByIdentity.set(identity, id)
    scopeOrder.push(id)
    selectionContextBytes += identityBytes(identity)
    evictSelection()
    return selectionScopes.get(id) ?? null
  }

  function statusFromScope(
    identity: string,
    path: string,
  ): ResultTreeSelectionStatus | undefined {
    const id = scopeIdByIdentity.get(identity)
    if (id === undefined) return undefined
    const scope = selectionScopes.get(id)
    if (scope === undefined) return undefined
    const status = scope.statuses.get(path)
    if (status === undefined) return undefined
    scope.statuses.delete(path)
    scope.statuses.set(path, status)
    touchScope(id)
    return status
  }

  function summaryFromScope(
    identity: string,
  ): ResultSelectionSummary | undefined {
    const id = scopeIdByIdentity.get(identity)
    if (id === undefined) return undefined
    const scope = selectionScopes.get(id)
    if (scope === undefined || scope.summary === null) return undefined
    touchScope(id)
    return scope.summary
  }

  /**
   * Retain per-path statuses only. A status-only read never touches the
   * summary, so a stale or unknown summary can never be replaced by a fake
   * value.
   */
  function storeSelectionStatuses(
    identity: string,
    statuses: ReadonlyArray<ResultTreeSelectionStatus>,
  ): void {
    if (disposed) return
    const scope = ensureScope(identity)
    if (scope === null) return
    for (const status of statuses) {
      if (!selectionScopes.has(scope.id)) return
      const previous = scope.statuses.get(status.path)
      if (previous !== undefined) {
        selectionContextBytes -= estimateStatusBytes(previous).bytes
        scope.statuses.delete(status.path)
      }
      scope.statuses.set(status.path, status)
      selectionContextBytes += estimateStatusBytes(status).bytes
      evictSelection()
    }
  }

  function storeSelectionView(
    identity: string,
    view: ResultTreeSelectionView,
  ): void {
    if (disposed) return
    const scope = ensureScope(identity)
    if (scope === null) return
    if (scope.summary === null) {
      scope.summary = view.summary
      selectionContextBytes += estimateSummaryBytes(view.summary).bytes
      evictSelection()
      if (!selectionScopes.has(scope.id)) return
    }
    storeSelectionStatuses(identity, view.statuses)
  }

  function makeLookups(working?: WindowWorking): WindowLookups {
    return {
      reveal: (query) =>
        working?.reveals.get(revealKey(query)) ?? reveals.get(revealKey(query)),
      folderTotal: (filter, parentPath) =>
        working?.totals.get(totalKey(filter, parentPath)) ??
        folderTotals.get(totalKey(filter, parentPath)),
      page: (query) =>
        working?.pages.get(pageCacheKey(query)) ??
        pages.get(pageCacheKey(query)),
      status: (identity, path) =>
        working?.statuses.get(path) ?? statusFromScope(identity, path),
      summary: (identity) => working?.summary ?? summaryFromScope(identity),
    }
  }

  function absorbPage(
    working: WindowWorking | undefined,
    requestKey: string,
    retainPage: boolean,
    page: ResultTreeChildPage,
  ): void {
    if (working === undefined) return
    working.totals.set(totalKey(page.filter, page.parentPath), page.total)
    if (retainPage) working.pages.set(requestKey, page)
  }

  function fetchPage(
    query: ResultTreeChildrenQuery,
    priority: ResultTreeCachePriority,
    working?: WindowWorking,
    retainPage = true,
  ): Promise<ResultTreeChildPage> {
    const knownTotal = folderTotals.get(
      totalKey(query.filter, query.parentPath),
    )
    const clampedQuery: ResultTreeChildrenQuery =
      knownTotal === undefined
        ? query
        : {
            ...query,
            pageIndex: clampPageIndex(query.pageIndex, knownTotal),
          }
    const requestKey = pageCacheKey(clampedQuery)
    const cached = pages.get(requestKey)
    if (cached !== undefined) {
      counters.pageHits += 1
      absorbPage(working, requestKey, retainPage, cached)
      return Promise.resolve(cached)
    }
    const existing = pageInflight.get(requestKey)
    if (existing !== undefined && !existing.dropped()) {
      counters.inflightDeduped += 1
      if (priority === 'foreground' && !existing.started()) existing.promote()
      return existing.promise.then((page) => {
        absorbPage(working, requestKey, retainPage, page)
        return page
      })
    }
    if (existing !== undefined) pageInflight.delete(requestKey)
    counters.pageMisses += 1
    const expected = generation
    const entry = createInflightEntry(
      () =>
        source.childrenPage(clampedQuery).then((page) => {
          if (!disposed && generation === expected) {
            pages.set(
              pageCacheKey({ ...clampedQuery, pageIndex: page.pageIndex }),
              page,
            )
            folderTotals.set(totalKey(page.filter, page.parentPath), page.total)
          }
          return page
        }),
      priority,
      scheduler,
    )
    pageInflight.set(requestKey, entry)
    entry.promise.then(
      () => {
        if (pageInflight.get(requestKey) === entry)
          pageInflight.delete(requestKey)
      },
      () => {
        if (pageInflight.get(requestKey) === entry)
          pageInflight.delete(requestKey)
      },
    )
    return entry.promise.then((page) => {
      absorbPage(working, requestKey, retainPage, page)
      return page
    })
  }

  function fetchReveal(
    query: ResultTreeRevealQuery,
    priority: ResultTreeCachePriority,
    working?: WindowWorking,
  ): Promise<ResultTreeReveal> {
    const key = revealKey(query)
    const cached = reveals.get(key)
    if (cached !== undefined) {
      counters.revealHits += 1
      working?.reveals.set(key, cached)
      return Promise.resolve(cached)
    }
    const existing = revealInflight.get(key)
    if (existing !== undefined && !existing.dropped()) {
      counters.inflightDeduped += 1
      if (priority === 'foreground' && !existing.started()) existing.promote()
      return existing.promise.then((reveal) => {
        working?.reveals.set(key, reveal)
        return reveal
      })
    }
    if (existing !== undefined) revealInflight.delete(key)
    counters.revealMisses += 1
    const expected = generation
    const entry = createInflightEntry(
      () =>
        source.reveal(query).then((reveal) => {
          if (!disposed && generation === expected) reveals.set(key, reveal)
          return reveal
        }),
      priority,
      scheduler,
    )
    revealInflight.set(key, entry)
    entry.promise.then(
      () => {
        if (revealInflight.get(key) === entry) revealInflight.delete(key)
      },
      () => {
        if (revealInflight.get(key) === entry) revealInflight.delete(key)
      },
    )
    return entry.promise.then((reveal) => {
      working?.reveals.set(key, reveal)
      return reveal
    })
  }

  function selectionViewFrom(
    identity: string,
    paths: ReadonlyArray<string>,
    working: WindowWorking,
    fallbackSummary: ResultSelectionSummary,
  ): ResultTreeSelectionView {
    const summary = working.summary ?? fallbackSummary
    return {
      summary,
      statuses: paths.map(
        (path) =>
          working.statuses.get(path) ??
          statusFromScope(identity, path) ??
          unselectedStatus(path),
      ),
    }
  }

  /**
   * Fetch only the per-path statuses that are not resident or in working
   * state. The optional status-only source method is used when available;
   * older sources fall back to the full selection view. This never reads or
   * stores a summary.
   */
  function fetchSelectionStatuses(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
    priority: ResultTreeCachePriority,
    working: WindowWorking,
  ): Promise<ResultTreeSelectionStatus[]> {
    const identity = selectionIdentity(selection)
    const missing: string[] = []
    const seen = new Set<string>()
    for (const path of paths) {
      if (seen.has(path)) continue
      seen.add(path)
      if (
        working.statuses.get(path) === undefined &&
        statusFromScope(identity, path) === undefined
      ) {
        missing.push(path)
      }
    }
    if (missing.length === 0) {
      counters.selectionStatusHits += 1
      for (const path of paths) {
        const status = statusFromScope(identity, path)
        if (status !== undefined && !working.statuses.has(path)) {
          working.statuses.set(path, status)
        }
      }
      return Promise.resolve([])
    }
    const statusSource = source.selectionStatuses
    if (statusSource === undefined) {
      // Legacy sources expose statuses only inside the full view. Its summary
      // is discarded here and the delta statuses still fill the working map.
      return fetchSelection(selection, missing, priority, working).then(
        (view) => view.statuses,
      )
    }
    counters.selectionStatusMisses += 1
    const key = `${identity}\u0000${missing.join('\u0001')}`
    const existing = selectionStatusesInflight.get(key)
    if (existing !== undefined && !existing.dropped()) {
      counters.inflightDeduped += 1
      if (priority === 'foreground' && !existing.started()) existing.promote()
      return existing.promise.then((statuses) => {
        for (const status of statuses) {
          working.statuses.set(status.path, status)
        }
        return statuses
      })
    }
    if (existing !== undefined) selectionStatusesInflight.delete(key)
    const expected = generation
    const entry = createInflightEntry(
      () =>
        statusSource(selection, missing).then((statuses) => {
          if (!disposed && generation === expected) {
            storeSelectionStatuses(identity, statuses)
          }
          return statuses
        }),
      priority,
      scheduler,
    )
    selectionStatusesInflight.set(key, entry)
    entry.promise.then(
      () => {
        if (selectionStatusesInflight.get(key) === entry) {
          selectionStatusesInflight.delete(key)
        }
      },
      () => {
        if (selectionStatusesInflight.get(key) === entry) {
          selectionStatusesInflight.delete(key)
        }
      },
    )
    return entry.promise.then((statuses) => {
      for (const status of statuses) {
        working.statuses.set(status.path, status)
      }
      return statuses
    })
  }

  function fetchSelection(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
    priority: ResultTreeCachePriority,
    working: WindowWorking,
  ): Promise<ResultTreeSelectionView> {
    const identity = selectionIdentity(selection)
    const missing: string[] = []
    const seen = new Set<string>()
    for (const path of paths) {
      if (seen.has(path)) continue
      seen.add(path)
      if (
        working.statuses.get(path) === undefined &&
        statusFromScope(identity, path) === undefined
      ) {
        missing.push(path)
      }
    }
    const summary = working.summary ?? summaryFromScope(identity)
    if (missing.length === 0 && summary !== undefined) {
      counters.selectionHits += 1
      if (working.summary === null) working.summary = summary
      for (const path of paths) {
        const status = statusFromScope(identity, path)
        if (status !== undefined && !working.statuses.has(path)) {
          working.statuses.set(path, status)
        }
      }
      return Promise.resolve(
        selectionViewFrom(identity, paths, working, summary),
      )
    }
    if (summary !== undefined && source.selectionStatuses !== undefined) {
      // The exact summary for this identity is resident. Only the status
      // delta is read, so a global summary is never recomputed per path.
      if (working.summary === null) working.summary = summary
      return fetchSelectionStatuses(selection, missing, priority, working).then(
        () => selectionViewFrom(identity, paths, working, summary),
      )
    }
    counters.selectionMisses += 1
    const key = `${identity}\u0000${missing.join('\u0001')}`
    const existing = selectionInflight.get(key)
    if (existing !== undefined && !existing.dropped()) {
      counters.inflightDeduped += 1
      if (priority === 'foreground' && !existing.started()) existing.promote()
      return existing.promise.then((view) => {
        working.summary = view.summary
        for (const status of view.statuses) {
          working.statuses.set(status.path, status)
        }
        return selectionViewFrom(identity, paths, working, view.summary)
      })
    }
    if (existing !== undefined) selectionInflight.delete(key)
    const expected = generation
    const entry = createInflightEntry(
      () =>
        source.selection(selection, missing).then((view) => {
          if (!disposed && generation === expected) {
            storeSelectionView(identity, view)
          }
          return view
        }),
      priority,
      scheduler,
    )
    selectionInflight.set(key, entry)
    entry.promise.then(
      () => {
        if (selectionInflight.get(key) === entry) selectionInflight.delete(key)
      },
      () => {
        if (selectionInflight.get(key) === entry) selectionInflight.delete(key)
      },
    )
    return entry.promise.then((view) => {
      working.summary = view.summary
      for (const status of view.statuses) {
        working.statuses.set(status.path, status)
      }
      return selectionViewFrom(identity, paths, working, view.summary)
    })
  }

  async function ensureMisses(
    missing: ReadonlyArray<CacheMiss>,
    priority: ResultTreeCachePriority,
    working: WindowWorking,
  ): Promise<void> {
    const tasks: Array<Promise<void>> = []
    for (const item of missing) {
      if (item.kind === 'reveal') {
        tasks.push(
          fetchReveal(item.query, priority, working).then(() => undefined),
        )
      } else if (item.kind === 'folder') {
        tasks.push(
          fetchPage(
            {
              parentPath: item.parentPath,
              filter: item.filter,
              pageIndex: 0,
            },
            priority,
            working,
            item.parentPath === rootPath,
          ).then(() => undefined),
        )
      } else if (item.kind === 'page') {
        tasks.push(
          fetchPage(item.query, priority, working, true).then(() => undefined),
        )
      } else {
        tasks.push(
          fetchSelectionStatuses(
            item.selection,
            item.paths,
            priority,
            working,
          ).then(() => undefined),
        )
      }
    }
    if (priority === 'foreground') {
      await Promise.all(tasks)
    } else {
      await Promise.allSettled(tasks)
    }
  }

  function computeWindow(
    query: ResultTreeQuery,
    lookups: WindowLookups,
  ): ComputeResult {
    if (!Number.isSafeInteger(query.pageIndex)) {
      throw new Error('Result tree page index must be an integer.')
    }
    const requestedPage = Math.max(0, query.pageIndex)
    const expandedPaths = normalizeExpandedPaths(query.expandedPaths)
    const identity = selectionIdentity(query.selection)
    const misses: CacheMiss[] = []
    const revealByPath = new Map<string, ResultTreeReveal>()
    const revealPaths = new Set(expandedPaths)
    const requestedReveal = query.revealPath ?? null
    if (requestedReveal !== null && requestedReveal !== rootPath) {
      revealPaths.add(requestedReveal)
    }
    for (const path of revealPaths) {
      const reveal = lookups.reveal({ path, filter: query.filter })
      if (reveal === undefined) {
        misses.push({ kind: 'reveal', query: { path, filter: query.filter } })
      } else {
        revealByPath.set(path, reveal)
      }
    }
    if (misses.length > 0) return { status: 'miss', missing: misses }

    const rootPageQuery: ResultTreeChildrenQuery = {
      parentPath: rootPath,
      filter: query.filter,
      pageIndex: 0,
    }
    const rootPage = lookups.page(rootPageQuery)
    if (rootPage === undefined) {
      return {
        status: 'miss',
        missing: [
          { kind: 'folder', filter: query.filter, parentPath: rootPath },
        ],
      }
    }

    const rootNode: ExpansionNode = {
      path: rootPath,
      parentPath: null,
      relativeIndex: 0,
      childCount: rootPage.total,
      contribution: 0,
      children: [],
      childrenByIndex: new Map(),
      prefixExtras: [0],
    }
    const nodesByPath = new Map<string, ExpansionNode>([[rootPath, rootNode]])
    for (const path of expandedPaths) {
      const reveal = revealByPath.get(path)
      if (reveal === undefined || reveal.relativeIndex === null) continue
      const parentPath =
        reveal.ancestorPaths.length > 0
          ? reveal.ancestorPaths[reveal.ancestorPaths.length - 1]
          : rootPath
      const parent = nodesByPath.get(parentPath)
      if (parent === undefined) continue
      const node: ExpansionNode = {
        path,
        parentPath,
        relativeIndex: reveal.relativeIndex,
        childCount: 0,
        contribution: 0,
        children: [],
        childrenByIndex: new Map(),
        prefixExtras: [0],
      }
      nodesByPath.set(path, node)
      parent.children.push(node)
    }

    for (const node of nodesByPath.values()) {
      if (node.path === rootPath) continue
      const total =
        lookups.folderTotal(query.filter, node.path) ??
        lookups.page({
          parentPath: node.path,
          filter: query.filter,
          pageIndex: 0,
        })?.total
      if (total === undefined) {
        misses.push({
          kind: 'folder',
          filter: query.filter,
          parentPath: node.path,
        })
      } else {
        node.childCount = total
      }
    }
    if (misses.length > 0) return { status: 'miss', missing: misses }

    function contributionOf(node: ExpansionNode): number {
      let extra = 0
      for (const child of node.children) extra += contributionOf(child) - 1
      return 1 + node.childCount + extra
    }

    function extrasBeforeIndex(
      node: ExpansionNode,
      childIndex: number,
    ): number {
      let low = 0
      let high = node.children.length
      while (low < high) {
        const mid = Math.floor((low + high) / 2)
        if (node.children[mid].relativeIndex < childIndex) low = mid + 1
        else high = mid
      }
      return node.prefixExtras[low]
    }

    function rowIndexOf(node: ExpansionNode): number {
      if (node.parentPath === null) return -1
      const parent = nodesByPath.get(node.parentPath)
      if (parent === undefined) {
        throw new Error(`Result tree parent is missing: ${node.parentPath}`)
      }
      const base = parent.path === rootPath ? 0 : rowIndexOf(parent) + 1
      return (
        base +
        node.relativeIndex +
        extrasBeforeIndex(parent, node.relativeIndex)
      )
    }

    for (const node of nodesByPath.values()) {
      node.contribution = contributionOf(node)
    }
    for (const node of nodesByPath.values()) {
      node.children.sort(
        (left, right) => left.relativeIndex - right.relativeIndex,
      )
      node.childrenByIndex = new Map(
        node.children.map((child) => [child.relativeIndex, child]),
      )
      node.prefixExtras = [0]
      for (const child of node.children) {
        const previous = node.prefixExtras[node.prefixExtras.length - 1]
        node.prefixExtras.push(previous + child.contribution - 1)
      }
    }

    const total =
      rootNode.childCount +
      rootNode.children.reduce((sum, child) => sum + child.contribution - 1, 0)
    const pageCount = pageCountFor(total)
    const pageIndex = Math.min(requestedPage, pageCount - 1)
    const pageStart = pageIndex * PAGE_SIZE
    const pageEnd = pageStart + PAGE_SIZE

    const emitted: ResultTreeChildRow[] = []
    const missingPages: ResultTreeChildrenQuery[] = []
    const missingPageKeys = new Set<string>()

    function childRowIndex(node: ExpansionNode, childIndex: number): number {
      const base = node.path === rootPath ? 0 : rowIndexOf(node) + 1
      return base + childIndex + extrasBeforeIndex(node, childIndex)
    }

    function childSubtreeEnd(node: ExpansionNode, childIndex: number): number {
      const rowIndex = childRowIndex(node, childIndex)
      const child = node.childrenByIndex.get(childIndex)
      return rowIndex + (child === undefined ? 1 : child.contribution)
    }

    /**
     * First child whose subtree reaches `target` or beyond. Searching subtree
     * ends (not row starts) skips a huge expanded child without walking its
     * siblings one by one.
     */
    function firstChildIndexForWindow(
      node: ExpansionNode,
      target: number,
    ): number {
      let low = 0
      let high = node.childCount
      while (low < high) {
        const mid = Math.floor((low + high) / 2)
        if (childSubtreeEnd(node, mid) > target) high = mid
        else low = mid + 1
      }
      return low
    }

    function lookupRow(
      node: ExpansionNode,
      childIndex: number,
    ): ResultTreeChildRow | undefined {
      const rowPageIndex = Math.floor(childIndex / PAGE_SIZE)
      const pageQuery: ResultTreeChildrenQuery = {
        parentPath: node.path,
        filter: query.filter,
        pageIndex: rowPageIndex,
      }
      const page = lookups.page(pageQuery)
      if (page === undefined) {
        const key = `${node.path}\u0000${rowPageIndex}`
        if (!missingPageKeys.has(key)) {
          missingPageKeys.add(key)
          missingPages.push(pageQuery)
        }
        return undefined
      }
      return page.rows[childIndex % PAGE_SIZE]
    }

    function walk(node: ExpansionNode): void {
      let childIndex = firstChildIndexForWindow(node, pageStart)
      while (childIndex < node.childCount) {
        const rowIndex = childRowIndex(node, childIndex)
        if (rowIndex >= pageEnd) break
        const child = node.childrenByIndex.get(childIndex)
        if (rowIndex >= pageStart) {
          const row = lookupRow(node, childIndex)
          if (row !== undefined) emitted.push(row)
        }
        if (child !== undefined) walk(child)
        childIndex += 1
      }
    }

    walk(rootNode)
    if (missingPages.length > 0) {
      return {
        status: 'miss',
        missing: missingPages.map((pageQuery) => ({
          kind: 'page',
          query: pageQuery,
        })),
      }
    }

    const summary = lookups.summary(identity)
    const statusByPath = new Map<string, ResultTreeSelectionStatus>()
    const missingStatuses: string[] = []
    for (const row of emitted) {
      const status = lookups.status(identity, row.path)
      if (status === undefined) missingStatuses.push(row.path)
      else statusByPath.set(row.path, status)
    }
    // Without a resident summary the root row's state comes from the root's
    // own path status, so expansion never waits on global summary counts.
    const rootStatus =
      summary === undefined ? lookups.status(identity, rootPath) : undefined
    if (summary === undefined && rootStatus === undefined) {
      missingStatuses.push(rootPath)
    }
    if (missingStatuses.length > 0) {
      return {
        status: 'miss',
        missing: [
          {
            kind: 'selection-status',
            selection: query.selection,
            paths: missingStatuses,
          },
        ],
      }
    }

    const rows: ResultTreeRow[] = []
    for (const row of emitted) {
      const status = statusByPath.get(row.path)
      if (status === undefined) {
        throw new Error(`Result tree selection status is missing: ${row.path}`)
      }
      rows.push({
        ...row,
        selectionState: status.state,
        includedByPath: status.includedByPath,
        includedByName: status.includedByName,
      })
    }

    const rootState: ResultTreeSelectionState =
      summary !== undefined
        ? summary.selectedCount > 0
          ? 'mixed'
          : 'unselected'
        : rootStatus !== undefined && rootStatus.state === 'unselected'
          ? 'unselected'
          : 'mixed'
    const root: ResultTreeRow = {
      ...rootPage.parent,
      selectionState: rootState,
      includedByPath: null,
      includedByName: null,
    }

    let reveal: ResultTreeReveal | null = null
    if (requestedReveal !== null) {
      if (requestedReveal === rootPath) {
        reveal = {
          path: rootPath,
          ancestorPaths: [],
          relativeIndex: null,
          visibleIndex: null,
        }
      } else {
        const target = revealByPath.get(requestedReveal)
        if (target === undefined) {
          throw new Error(`Result tree reveal is missing: ${requestedReveal}`)
        }
        const parentPath =
          target.ancestorPaths.length > 0
            ? target.ancestorPaths[target.ancestorPaths.length - 1]
            : rootPath
        const parent = nodesByPath.get(parentPath)
        const visibleIndex =
          target.relativeIndex !== null && parent !== undefined
            ? childRowIndex(parent, target.relativeIndex)
            : null
        reveal = { ...target, visibleIndex }
      }
    }

    return {
      status: 'ready',
      window: {
        root,
        rows,
        filter: query.filter,
        expandedPaths,
        pageIndex,
        pageCount,
        from: total === 0 ? 0 : pageStart + 1,
        to: pageStart + rows.length,
        total,
        reveal,
      },
    }
  }

  async function composeWindow(
    query: ResultTreeQuery,
    priority: ResultTreeCachePriority,
  ): Promise<ResultTreeWindow> {
    const releaseForeground =
      priority === 'foreground'
        ? scheduler.reserveForegroundCompose()
        : () => {}
    try {
      const working = createWorking()
      const lookups = makeLookups(working)
      for (let round = 0; round < MAX_COMPOSE_ROUNDS; round += 1) {
        ensureOpen()
        const result = computeWindow(query, lookups)
        if (result.status === 'ready') return result.window
        await ensureMisses(result.missing, priority, working)
      }
      throw new Error('Result tree cache could not converge on the window.')
    } finally {
      releaseForeground()
    }
  }

  function enqueueBackground(start: () => Promise<void>): void {
    if (disposed) return
    counters.prefetchEnqueued += 1
    void start().catch(() => {})
  }

  async function planPrefetch(query: ResultTreeQuery): Promise<void> {
    const working = createWorking()
    const lookups = makeLookups(working)
    try {
      for (let round = 0; round < PREFETCH_PLAN_ROUNDS; round += 1) {
        if (disposed) return
        const result = computeWindow(query, lookups)
        if (result.status === 'ready') return
        const pagesBefore = working.pages.size
        const revealsBefore = working.reveals.size
        const statusesBefore = working.statuses.size
        await ensureMisses(result.missing, 'background', working)
        if (
          working.pages.size === pagesBefore &&
          working.reveals.size === revealsBefore &&
          working.statuses.size === statusesBefore
        ) {
          return
        }
      }
    } catch {
      return
    }
  }

  function prefetchTreeWindow(query: ResultTreeQuery): void {
    if (disposed) return
    void planPrefetch(query)
  }

  function prefetchChildren(
    queries: ReadonlyArray<ResultTreeChildrenQuery>,
  ): void {
    if (disposed) return
    for (const query of queries) {
      enqueueBackground(() =>
        fetchPage(query, 'background').then(() => undefined),
      )
      if (query.pageIndex !== 0) {
        enqueueBackground(() =>
          fetchPage({ ...query, pageIndex: 0 }, 'background').then(
            () => undefined,
          ),
        )
      }
    }
  }

  return {
    async childrenPage(query) {
      ensureOpen()
      return fetchPage(query, 'foreground')
    },
    async reveal(query) {
      ensureOpen()
      return fetchReveal(query, 'foreground')
    },
    async treeSelection(selection, paths) {
      ensureOpen()
      return fetchSelection(selection, paths, 'foreground', createWorking())
    },
    treeWindow(query) {
      if (disposed) return Promise.reject(new Error(DISPOSED_MESSAGE))
      return composeWindow(query, 'foreground')
    },
    peekTreeWindow(query) {
      if (disposed) return null
      try {
        const result = computeWindow(query, makeLookups())
        return result.status === 'ready' ? result.window : null
      } catch {
        return null
      }
    },
    prefetchChildren,
    prefetchTreeWindow,
    stats() {
      return {
        residentRows: payloadBudget.residentRows,
        residentBytes:
          payloadBudget.residentBytes +
          metadataBudget.residentBytes +
          selectionContextBytes,
        payloadBytes: payloadBudget.residentBytes,
        metadataBytes: metadataBudget.residentBytes,
        selectionContextBytes,
        selectionStatuses: [...selectionScopes.values()].reduce(
          (total, scope) => total + scope.statuses.size,
          0,
        ),
        selectionStatusEvictions: counters.selectionStatusEvictions,
        selectionScopeEvictions: counters.selectionScopeEvictions,
        pageHits: counters.pageHits,
        pageMisses: counters.pageMisses,
        revealHits: counters.revealHits,
        revealMisses: counters.revealMisses,
        selectionHits: counters.selectionHits,
        selectionMisses: counters.selectionMisses,
        selectionStatusHits: counters.selectionStatusHits,
        selectionStatusMisses: counters.selectionStatusMisses,
        prefetchEnqueued: counters.prefetchEnqueued,
        prefetchStarted: counters.prefetchStarted,
        prefetchDropped: counters.prefetchDropped,
        inflightDeduped: counters.inflightDeduped,
        evictions:
          payloadBudget.evictions +
          metadataBudget.evictions +
          counters.selectionStatusEvictions +
          counters.selectionScopeEvictions,
        disposed,
      }
    },
    dispose() {
      if (disposed) return
      disposed = true
      generation += 1
      scheduler.stop()
      pages.clear()
      folderTotals.clear()
      reveals.clear()
      payloadBudget.clear()
      metadataBudget.clear()
      selectionScopes.clear()
      scopeIdByIdentity.clear()
      scopeOrder.length = 0
      selectionContextBytes = 0
      pageInflight.clear()
      revealInflight.clear()
      selectionInflight.clear()
      selectionStatusesInflight.clear()
    },
  }
}
