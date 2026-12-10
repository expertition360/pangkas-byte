/**
 * Scan gateway: one typed surface for the UI with two implementations.
 *
 * - Desktop: real Tauri commands through scan-adapter + classifier.
 * - Web preview / E2E: an in-memory demo volume so the entire loop is
 *   exercisable in a plain browser, using the same classifier and rule pack
 *   as production. Implementation is chosen by probing for the desktop
 *   shell once, through a typed system-info call.
 */

import { Effect, Schema } from 'effect'
import { invoke, isTauri } from '@tauri-apps/api/core'
import {
  cancelScan as desktopCancel,
  refreshScanSubtrees as desktopRefreshScanSubtrees,
  startScan as desktopStart,
  type NativeScanHandle,
  type ProgressSnapshot,
} from './scan-adapter'
import {
  type DirNode,
  type FileNode,
  type ScanResult,
  type TreeNode,
} from './scan-wire'
import {
  classifyItem,
  isPermanentSafeReceipt,
  isProtectedForDeletion,
  type ClassifyContext,
  type ClassifiedItem,
} from './classifier'
import {
  DEFAULT_RULE_PACK_JSON,
  resolveRulePack,
  type RulePack,
} from './rule-pack'
import {
  PreparedResultModel,
  type CleanupReviewBatch,
  type ResultSelection,
} from './result-model'
import { ByteCount } from './result-worker-protocol'

export type ScanProgress = ProgressSnapshot

export interface SystemInfo {
  homePath: string
  platform: 'darwin' | 'linux' | 'win32'
  nowEpochSecs: number
  sandboxed?: boolean
  grantedRoots?: readonly string[]
}

export interface UserSettings {
  staleDays: number
  largeMb: number
}

export interface ScanRequest {
  target: string
  staleDays: number
  largeMb: number
  /** Keep every file as an individual result for a user-selected folder. */
  retainAllFiles: boolean
}

export const DEFAULT_SETTINGS: UserSettings = { staleDays: 90, largeMb: 100 }

// ---------- system info ----------

const SystemInfoWire = Schema.Struct({
  home_path: Schema.String,
  platform: Schema.Union([
    Schema.Literal('macos'),
    Schema.Literal('linux'),
    Schema.Literal('windows'),
  ]),
  now_epoch_secs: Schema.Natural,
  sandboxed: Schema.optional(Schema.Boolean),
  granted_roots: Schema.optional(Schema.Array(Schema.String)),
})

const BatchOutcomeWire = Schema.Struct({
  requested: Schema.Natural,
  succeeded_count: Schema.Natural,
  succeeded: Schema.Array(
    Schema.Struct({ path: Schema.String, logical_bytes: ByteCount }),
  ),
  bytes_affected: ByteCount,
  failure_count: Schema.Natural,
  retryable_failures: Schema.Natural,
  failures: Schema.Array(
    Schema.Struct({ path: Schema.String, reason: Schema.String }),
  ),
  skipped_count: Schema.Natural,
  skipped: Schema.Array(
    Schema.Struct({ path: Schema.String, reason: Schema.String }),
  ),
  warning: Schema.NullOr(Schema.String),
})
const SelectionOutcomeWire = Schema.Struct({
  requested: Schema.Natural,
  processed: Schema.Natural,
  succeeded: Schema.Natural,
  failure_count: Schema.Natural,
  retryable_failures: Schema.Natural,
  failures: Schema.Array(
    Schema.Struct({ path: Schema.String, reason: Schema.String }),
  ),
  skipped_count: Schema.Natural,
  skipped: Schema.Array(
    Schema.Struct({ path: Schema.String, reason: Schema.String }),
  ),
  bytes_affected: ByteCount,
  group_id: Schema.String,
  incomplete: Schema.Boolean,
  incomplete_reason: Schema.NullOr(Schema.String),
  warning: Schema.NullOr(Schema.String),
})

const decodeSystemInfoWire = Schema.decodeUnknownSync(SystemInfoWire)
const decodeBatchOutcomeWire = Schema.decodeUnknownSync(BatchOutcomeWire)
const decodeSelectionOutcomeWire =
  Schema.decodeUnknownSync(SelectionOutcomeWire)

class DesktopGatewayError extends Schema.TaggedError<DesktopGatewayError>()(
  'DesktopGatewayError',
  {
    boundary: Schema.String,
    message: Schema.String,
    cause: Schema.Defect(),
  },
) {}

function describeUnknown(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

function runDesktopEffect<A, E>(
  effect: Effect.Effect<A, E>,
  boundary: string,
): Promise<A> {
  return Effect.runPromise(
    effect.pipe(
      Effect.tapCause((cause) =>
        Effect.logError(cause).pipe(
          Effect.annotateLogs({ component: 'scan-gateway', boundary }),
        ),
      ),
    ),
  )
}

function normalizePlatform(
  os: 'macos' | 'linux' | 'windows',
): SystemInfo['platform'] {
  if (os === 'macos') return 'darwin'
  if (os === 'linux') return 'linux'
  return 'win32'
}

async function fetchDesktopSystemInfo(
  invokeCommand: typeof invoke,
): Promise<SystemInfo> {
  const wire = await runDesktopEffect(
    Effect.tryPromise({
      try: async () =>
        decodeSystemInfoWire(await invokeCommand<unknown>('get_system_info')),
      catch: (cause) =>
        new DesktopGatewayError({
          boundary: 'tauri-get-system-info',
          message: `get_system_info failed inside the Tauri boundary: ${describeUnknown(cause)}`,
          cause,
        }),
    }),
    'tauri-get-system-info',
  )
  const platform = normalizePlatform(wire.platform)
  if (!isAbsolutePath(wire.home_path, platform)) {
    throw new Error('The desktop shell returned a non-absolute home path.')
  }
  return {
    homePath: wire.home_path,
    platform,
    nowEpochSecs: wire.now_epoch_secs,
    sandboxed: wire.sandboxed ?? false,
    grantedRoots: wire.granted_roots ?? [],
  }
}

function isAbsolutePath(
  path: string,
  platform: SystemInfo['platform'],
): boolean {
  return platform === 'win32'
    ? /^[a-z]:[\\/]/i.test(path) || path.startsWith('\\\\')
    : path.startsWith('/')
}

function comparablePath(
  path: string,
  platform: SystemInfo['platform'],
): string {
  const normalized = path.replaceAll('\\', '/').replace(/\/+$/, '') || '/'
  return platform === 'win32' || platform === 'darwin'
    ? normalized.toLowerCase()
    : normalized
}

function pathsOverlap(
  left: string,
  right: string,
  platform: SystemInfo['platform'],
): boolean {
  const a = comparablePath(left, platform)
  const b = comparablePath(right, platform)
  if (a === b) return true
  if (a === '/') return b.startsWith('/')
  if (b === '/') return a.startsWith('/')
  return a.startsWith(`${b}/`) || b.startsWith(`${a}/`)
}

function hasAncestorInSet(
  comparable: string,
  candidates: ReadonlySet<string>,
): boolean {
  if (comparable === '/') return false
  let cursor = comparable
  while (true) {
    const slash = cursor.lastIndexOf('/')
    if (slash < 0) return false
    if (slash === 0) return candidates.has('/')
    cursor = cursor.slice(0, slash)
    if (candidates.has(cursor)) return true
  }
}

function categoryPreservePrefixes(info: SystemInfo, target: string): string[] {
  const { pack } = resolveRulePack(DEFAULT_RULE_PACK_JSON)
  const separator = info.platform === 'win32' ? '\\' : '/'
  const home = info.homePath.replace(/[\\/]+$/, '')
  const prefixes = new Set<string>()
  for (const category of pack.categories) {
    for (const relativePath of category.homeRelativePaths) {
      const relative = relativePath.replaceAll(/[\\/]+/g, separator)
      const absolute = `${home}${separator}${relative}`
      if (pathsOverlap(absolute, target, info.platform)) prefixes.add(absolute)
    }
    for (const systemPath of category.systemAbsolutePaths ?? []) {
      const absolute = systemPath.replaceAll(/[\\/]+/g, separator)
      if (pathsOverlap(absolute, target, info.platform)) prefixes.add(absolute)
    }
  }
  return [...prefixes]
}

export function scanPreservePrefixes(
  info: SystemInfo,
  target: string,
  retainAllFiles: boolean,
): string[] {
  const prefixes = new Set(categoryPreservePrefixes(info, target))
  if (retainAllFiles) prefixes.add(target)
  return [...prefixes]
}

function mockSystemInfo(): Promise<SystemInfo> {
  return Promise.resolve({
    homePath: '/Users/demo',
    platform: 'darwin',
    nowEpochSecs: 1_700_000_000,
  })
}

// ---------- demo volume ----------

const MB = 1024 * 1024

function file(
  path: string,
  logicalBytes: number,
  modifiedTime: number,
): TreeNode {
  const node: FileNode = {
    path,
    logicalBytes,
    allocatedBytes: logicalBytes,
    modifiedTime,
    isSymlink: false,
    duplicateLink: false,
    countsTowardUnique: true,
  }
  return { kind: 'file', file: node }
}

/** Build a directory whose rollups are derived from its children. */
function assembleDir(path: string, children: TreeNode[]): DirNode {
  return assembleDirNode(path, children)
}

function assembleDirNode(path: string, children: TreeNode[]): DirNode {
  let logicalBytes = 0
  let notableFiles = 0
  let directories = 0
  for (const child of children) {
    if (child.kind === 'dir') {
      logicalBytes += child.dir.logicalBytes
      directories += child.dir.directories + 1
      notableFiles += child.dir.notableFiles
    } else {
      logicalBytes += child.file.logicalBytes
      notableFiles += 1
    }
  }
  return {
    path,
    logicalBytes,
    allocatedBytes: logicalBytes,
    allocatedKnown: true,
    notableFiles,
    directories,
    foldedFiles: 0,
    foldedBytes: 0,
    ageBands: [
      { files: 0, bytes: 0 },
      { files: 0, bytes: 0 },
    ],
    unknownGaps: 0,
    estimated: false,
    children,
  }
}

let baseMockVolume: DirNode | null = null

function baseVolume(): DirNode {
  if (baseMockVolume !== null) return structuredClone(baseMockVolume)
  const NOW = 1_700_000_000
  const DAY = 86_400

  const cacheLeaf = assembleDir('/Users/demo/.npm/_cacache', [
    file('/Users/demo/.npm/_cacache/index.json', 12 * MB, NOW - 2 * 3600),
  ])
  cacheLeaf.logicalBytes = Math.max(cacheLeaf.logicalBytes, 1_200 * MB)

  const derived = assembleDir(
    '/Users/demo/Library/Developer/Xcode/DerivedData',
    [
      file(
        '/Users/demo/Library/Developer/Xcode/DerivedData/build-index',
        8_800 * MB,
        NOW - 3 * DAY,
      ),
    ],
  )
  derived.logicalBytes = Math.max(derived.logicalBytes, 8_800 * MB)

  const npm = assembleDir('/Users/demo/.npm', [wrapDir(cacheLeaf)])
  const xcode = assembleDir('/Users/demo/Library/Developer/Xcode', [
    wrapDir(derived),
  ])
  const documents = assembleDir('/Users/demo/Documents', [
    file('/Users/demo/Documents/thesis-backup.zip', 2_200 * MB, NOW - 6 * DAY),
  ])
  const movies = assembleDir('/Users/demo/Movies', [
    file('/Users/demo/Movies/final-cut-archives', 22_000 * MB, NOW - 430 * DAY),
  ])
  const downloads = assembleDir('/Users/demo/Downloads', [
    file('/Users/demo/Downloads/old-installers', 3_300 * MB, NOW - 200 * DAY),
  ])

  const root = assembleDir('/Users/demo', [
    wrapDir(npm),
    wrapDir(xcode),
    wrapDir(documents),
    wrapDir(movies),
    wrapDir(downloads),
  ])

  baseMockVolume = root
  const snapshot: DirNode = structuredClone(baseMockVolume)
  return snapshot
}

function wrapDir(node: DirNode): TreeNode {
  return { kind: 'dir', dir: node }
}

function pruneDeleted(
  node: DirNode,
  deleted: ReadonlySet<string>,
): DirNode | null {
  if (deleted.has(node.path)) return null
  if (deleted.size === 0) return node
  let originalChildrenBytes = 0
  for (const child of node.children) {
    originalChildrenBytes +=
      child.kind === 'dir' ? child.dir.logicalBytes : child.file.logicalBytes
  }
  const syntheticRemainder = Math.max(
    0,
    node.logicalBytes - originalChildrenBytes,
  )
  const keptChildren: TreeNode[] = []
  for (const child of node.children) {
    if (child.kind === 'dir') {
      const kept = pruneDeleted(child.dir, deleted)
      if (kept !== null) keptChildren.push(wrapDir(kept))
    } else if (!deleted.has(child.file.path)) {
      keptChildren.push(child)
    }
  }
  // Recompute totals from survivors so numbers stay truthful after deletes.
  let logicalBytes = keptChildren.length > 0 ? syntheticRemainder : 0
  let notableFiles = 0
  let directories = 0
  for (const child of keptChildren) {
    if (child.kind === 'dir') {
      logicalBytes += child.dir.logicalBytes
      directories += child.dir.directories + 1
      notableFiles += child.dir.notableFiles
    } else {
      logicalBytes += child.file.logicalBytes
      notableFiles += 1
    }
  }
  return {
    ...node,
    logicalBytes,
    allocatedBytes: logicalBytes,
    notableFiles,
    directories,
    children: keptChildren,
  }
}

const webDeletedPaths = new Set<string>()
let webScanSequence = 0
let webActiveScan: { cancelled: boolean } | null = null
let webActiveAuthorization: WebAuthorization | null = null
let webCurrentAuthorization: WebAuthorization | null = null

interface WebAuthorization {
  scanId: string
  model: PreparedResultModel
  items: Map<string, WebAuthorizedItem>
}

interface WebAuthorizedItem {
  path: string
  kind: 'file' | 'dir'
  logicalBytes: number
  modifiedTime: number | null
  deletionAuthorized: boolean
  permanentSafe: boolean
  verdict: 'safe' | 'review'
  large: boolean
  stale: boolean
}

function collectWebAuthorization(
  root: DirNode,
  context: ClassifyContext,
  pack: RulePack,
): WebAuthorization['items'] {
  const items: WebAuthorization['items'] = new Map()
  const stack = [...root.children]
  while (stack.length > 0) {
    const node = stack.pop()
    if (node === undefined) break
    if (node.kind === 'file') {
      const receipt = classifyItem(
        {
          path: node.file.path,
          logicalBytes: node.file.logicalBytes,
          modifiedTime: node.file.modifiedTime,
          isDir: false,
        },
        context,
        pack,
      )
      const protectedForDeletion = isProtectedForDeletion(
        node.file.path,
        false,
        context,
        pack,
      )
      items.set(node.file.path, {
        path: node.file.path,
        kind: 'file',
        logicalBytes: node.file.logicalBytes,
        modifiedTime: node.file.modifiedTime,
        deletionAuthorized: !protectedForDeletion,
        permanentSafe: !protectedForDeletion && isPermanentSafeReceipt(receipt),
        verdict: receipt.verdict,
        large: receipt.flags.large,
        stale: receipt.flags.stale,
      })
      continue
    }
    const receipt = classifyItem(
      {
        path: node.dir.path,
        logicalBytes: node.dir.logicalBytes,
        modifiedTime: null,
        isDir: true,
      },
      context,
      pack,
    )
    const protectedForDeletion = isProtectedForDeletion(
      node.dir.path,
      true,
      context,
      pack,
    )
    items.set(node.dir.path, {
      path: node.dir.path,
      kind: 'dir',
      logicalBytes: node.dir.logicalBytes,
      modifiedTime: null,
      deletionAuthorized: !protectedForDeletion,
      permanentSafe: !protectedForDeletion && isPermanentSafeReceipt(receipt),
      verdict: receipt.verdict,
      large: receipt.flags.large,
      stale: receipt.flags.stale,
    })
    stack.push(...node.dir.children)
  }
  return items
}

function webClassifyContext(settings: UserSettings): ClassifyContext {
  return {
    homePath: '/Users/demo',
    platform: 'darwin',
    nowEpochSecs: 1_700_000_000,
    staleSecs: settings.staleDays * 86_400,
    largeBytes: settings.largeMb * MB,
  }
}

async function mockScan(
  cancelled = false,
  entriesSeen = 412_908,
): Promise<ScanResult> {
  const root = pruneDeleted(baseVolume(), webDeletedPaths)
  // SAFETY: baseVolume() always returns a full DirNode; the spread only
  // empties its children for the fully-cleaned edge case.
  const completeRoot =
    root ??
    ({
      ...baseVolume(),
      logicalBytes: 0,
      notableFiles: 0,
      children: [],
    } satisfies DirNode)
  const safeRoot = cancelled
    ? assembleDirNode(
        completeRoot.path,
        completeRoot.children.slice(
          0,
          Math.min(
            completeRoot.children.length,
            Math.ceil(entriesSeen / 50_000),
          ),
        ),
      )
    : completeRoot
  const scanId = cancelled ? null : `web-scan-${++webScanSequence}`
  return {
    root: safeRoot,
    cancelled,
    entriesSeen,
    policySkips: 0,
    durationMs: 5_214,
    gaps: [],
    gapOverflow: 0,
    scanId,
  }
}

// ---------- batch execution ----------

export interface BatchOutcome {
  movedPaths: string[]
  movedCount: number
  bytesAffected: number
  failures: Array<{ path: string; reason: string }>
  failureCount: number
  retryableFailures: number
  skipped: Array<{ path: string; reason: string }>
  skippedCount: number
  warning: string | null
}

export interface SelectionOutcome {
  requested: number
  processed: number
  moved: number
  bytesAffected: number
  failures: Array<{ path: string; reason: string }>
  failureCount: number
  retryableFailures: number
  skipped: Array<{ path: string; reason: string }>
  skippedCount: number
  groupId: string
  incomplete: boolean
  incompleteReason: string | null
  warning: string | null
}

export const PERMANENT_DELETE_CANCELLED_MESSAGE =
  'Permanent deletion cancelled by user'

export function isPermanentDeleteCancelledMessage(message: string): boolean {
  return message.includes(PERMANENT_DELETE_CANCELLED_MESSAGE)
}

export interface CleanupBatchRequest {
  scanId: string
  items: ReadonlyArray<TriageItem>
  mode: 'trash' | 'permanent'
  reviewToken?: string | undefined
}

export interface CleanupSelectionRequest {
  scanId: string
  selection: ResultSelection
  mode: 'trash' | 'permanent'
  reviewToken?: string | undefined
}

export interface RetryCleanupRequest {
  scanId: string
  groupId: string
}

function toBatchOutcome(report: typeof BatchOutcomeWire.Type): BatchOutcome {
  return {
    movedPaths: report.succeeded.map((item) => item.path),
    movedCount: report.succeeded_count,
    bytesAffected: report.bytes_affected,
    failures: [...report.failures],
    failureCount: report.failure_count,
    retryableFailures: report.retryable_failures,
    skipped: [...report.skipped],
    skippedCount: report.skipped_count,
    warning: report.warning,
  }
}

function toSelectionOutcome(
  report: typeof SelectionOutcomeWire.Type,
): SelectionOutcome {
  return {
    requested: report.requested,
    processed: report.processed,
    moved: report.succeeded,
    bytesAffected: report.bytes_affected,
    failures: [...report.failures],
    failureCount: report.failure_count,
    retryableFailures: report.retryable_failures,
    skipped: [...report.skipped],
    skippedCount: report.skipped_count,
    groupId: report.group_id,
    incomplete: report.incomplete,
    incompleteReason: report.incomplete_reason,
    warning: report.warning,
  }
}

async function desktopExecuteBatch(
  request: CleanupBatchRequest,
  invokeCommand: typeof invoke,
): Promise<BatchOutcome> {
  const payload = request.items.map((item) => ({
    path: item.path,
    kind: item.kind,
  }))
  const report = await runDesktopEffect(
    Effect.tryPromise({
      try: async () =>
        decodeBatchOutcomeWire(
          await invokeCommand<unknown>('execute_deletion_batch', {
            request: {
              scan_id: request.scanId,
              mode: request.mode,
              items: payload,
              review_token: request.reviewToken ?? '',
            },
          }),
        ),
      catch: (cause) =>
        new DesktopGatewayError({
          boundary: 'tauri-execute-deletion-batch',
          message: `execute_deletion_batch failed inside the Tauri boundary: ${describeUnknown(cause)}`,
          cause,
        }),
    }),
    'tauri-execute-deletion-batch',
  )
  return toBatchOutcome(report)
}

async function desktopExecuteSelection(
  request: CleanupSelectionRequest,
  invokeCommand: typeof invoke,
): Promise<SelectionOutcome> {
  const report = await runDesktopEffect(
    Effect.tryPromise({
      try: async () =>
        decodeSelectionOutcomeWire(
          await invokeCommand<unknown>('execute_selection_cleanup', {
            request: {
              scanId: request.scanId,
              selection: request.selection,
              mode: request.mode,
              reviewToken: request.reviewToken ?? '',
            },
          }),
        ),
      catch: (cause) =>
        new DesktopGatewayError({
          boundary: 'tauri-execute-selection-cleanup',
          message: `execute_selection_cleanup failed inside the Tauri boundary: ${describeUnknown(cause)}`,
          cause,
        }),
    }),
    'tauri-execute-selection-cleanup',
  )
  return toSelectionOutcome(report)
}

async function desktopRetryFailed(
  request: RetryCleanupRequest,
  invokeCommand: typeof invoke,
): Promise<SelectionOutcome> {
  const report = await runDesktopEffect(
    Effect.tryPromise({
      try: async () =>
        decodeSelectionOutcomeWire(
          await invokeCommand<unknown>('retry_selection_cleanup', {
            request: {
              scanId: request.scanId,
              groupId: request.groupId,
            },
          }),
        ),
      catch: (cause) =>
        new DesktopGatewayError({
          boundary: 'tauri-retry-selection-cleanup',
          message: `retry_selection_cleanup failed inside the Tauri boundary: ${describeUnknown(cause)}`,
          cause,
        }),
    }),
    'tauri-retry-selection-cleanup',
  )
  return toSelectionOutcome(report)
}

export const CLEANUP_REPORT_DETAIL_LIMIT = 100

interface WebCleanupGroup {
  mode: 'trash' | 'permanent'
  failedItems: Map<string, { path: string; kind: TriageItem['kind'] }>
}

const webCleanupGroups = new Map<string, WebCleanupGroup>()
const webTrashBatches: Array<{ groupId: string; paths: string[] }> = []
const webTransientFailures = new Set<string>()
let webBatchSequence = 0

const MAX_WEB_CLEANUP_HISTORY = 50

function createWebCleanupGroup(
  groupId: string,
  mode: 'trash' | 'permanent',
): WebCleanupGroup {
  const existing = webCleanupGroups.get(groupId)
  if (existing !== undefined) return existing
  if (webCleanupGroups.size >= MAX_WEB_CLEANUP_HISTORY) {
    const oldest = webCleanupGroups.keys().next().value
    if (oldest !== undefined) webCleanupGroups.delete(oldest)
  }
  const group = { mode, failedItems: new Map() }
  webCleanupGroups.set(groupId, group)
  return group
}

function webExecuteAuthorizedBatch(
  authorization: WebAuthorization,
  items: ReadonlyArray<TriageItem>,
  mode: 'trash' | 'permanent',
  groupId: string,
): BatchOutcome {
  if (items.length === 0) {
    throw new Error('The demo cleanup batch must contain at least one item.')
  }
  const comparablePaths = new Set<string>()
  for (const item of items) {
    const comparable = comparablePath(item.path, 'darwin')
    if (comparablePaths.has(comparable)) {
      throw new Error(`The demo cleanup batch repeats ${item.path}.`)
    }
    const authorized = authorization.items.get(item.path)
    if (
      authorized === undefined ||
      authorized.kind !== item.kind ||
      !authorized.deletionAuthorized ||
      !item.deletionAuthorized
    ) {
      throw new Error(`The demo cleanup item is not authorized: ${item.path}.`)
    }
    if (
      mode === 'permanent' &&
      (!authorized.permanentSafe ||
        !authorization.model.isPermanentSafe(item.path) ||
        authorization.model.hasReviewInSubtree(item.path))
    ) {
      throw new Error(
        `permanent cleanup is not allowed for item: ${item.path}.`,
      )
    }
    comparablePaths.add(comparable)
  }
  for (const comparable of comparablePaths) {
    if (hasAncestorInSet(comparable, comparablePaths)) {
      throw new Error('The demo cleanup batch contains overlapping paths.')
    }
  }

  // Match the desktop boundary: one accepted batch consumes the capability,
  // including when an individual mutation reports a failure.
  webActiveAuthorization = null
  const movedPaths: string[] = []
  const failures: BatchOutcome['failures'] = []
  const group = createWebCleanupGroup(groupId, mode)
  let failureCount = 0
  let bytesAffected = 0
  for (let offset = 0; offset < items.length; offset += 100) {
    const mutationBatch = items.slice(offset, offset + 100)
    for (const item of mutationBatch) {
      const transientFailureKey = `${groupId}:${item.path}`
      if (
        item.path.endsWith('/Downloads/old-installers') &&
        !webTransientFailures.has(transientFailureKey)
      ) {
        webTransientFailures.add(transientFailureKey)
        failureCount += 1
        if (failures.length < CLEANUP_REPORT_DETAIL_LIMIT)
          failures.push({
            path: item.path,
            reason: 'The demo file was busy. Close its owner and retry.',
          })
        group.failedItems.set(item.path, { path: item.path, kind: item.kind })
        continue
      }
      webDeletedPaths.add(item.path)
      movedPaths.push(item.path)
      group.failedItems.delete(item.path)
      webTransientFailures.delete(transientFailureKey)
      bytesAffected += authorization.items.get(item.path)?.logicalBytes ?? 0
    }
  }
  if (mode === 'trash' && movedPaths.length > 0) {
    webTrashBatches.push({ groupId, paths: [...movedPaths] })
    if (webTrashBatches.length > MAX_WEB_CLEANUP_HISTORY) {
      webTrashBatches.splice(
        0,
        webTrashBatches.length - MAX_WEB_CLEANUP_HISTORY,
      )
    }
  }
  if (group.failedItems.size === 0) webCleanupGroups.delete(groupId)
  return {
    movedPaths,
    movedCount: movedPaths.length,
    bytesAffected,
    failures,
    failureCount,
    retryableFailures: failureCount,
    skipped: [],
    skippedCount: 0,
    warning: null,
  }
}

async function webExecuteBatch(
  request: CleanupBatchRequest,
): Promise<BatchOutcome> {
  const authorization = webActiveAuthorization
  if (authorization === null || authorization.scanId !== request.scanId) {
    throw new Error('The demo cleanup capability is stale or unknown.')
  }
  // Validate the whole item request before consuming the one-shot capability.
  const groupId = `batch-${++webBatchSequence}`
  const outcome = webExecuteAuthorizedBatch(
    authorization,
    request.items,
    request.mode,
    groupId,
  )
  webActiveAuthorization = null
  return outcome
}

export function mergeSelectionOutcomes(
  current: SelectionOutcome,
  next: SelectionOutcome,
): SelectionOutcome {
  return {
    requested: Math.max(current.requested, next.requested),
    processed: current.processed + next.processed,
    moved: current.moved + next.moved,
    bytesAffected: current.bytesAffected + next.bytesAffected,
    failures: [...current.failures, ...next.failures].slice(
      0,
      CLEANUP_REPORT_DETAIL_LIMIT,
    ),
    failureCount: current.failureCount + next.failureCount,
    retryableFailures: current.retryableFailures + next.retryableFailures,
    skipped: [...current.skipped, ...next.skipped].slice(
      0,
      CLEANUP_REPORT_DETAIL_LIMIT,
    ),
    skippedCount: current.skippedCount + next.skippedCount,
    groupId: next.groupId || current.groupId,
    incomplete: current.incomplete || next.incomplete,
    incompleteReason: next.incompleteReason ?? current.incompleteReason,
    warning: next.warning ?? current.warning,
  }
}

async function webExecuteSelection(
  request: CleanupSelectionRequest,
): Promise<SelectionOutcome> {
  const authorization = webActiveAuthorization
  if (authorization === null || authorization.scanId !== request.scanId) {
    throw new Error('The demo cleanup capability is stale or unknown.')
  }

  // Validate emptiness and permanent-mode safety before consuming the
  // one-shot capability.
  const firstReview = authorization.model.reviewSelectionChunk(
    request.selection,
    0,
  )
  if (firstReview.total === 0) {
    throw new Error(
      'The demo cleanup selection must contain at least one item.',
    )
  }
  if (request.mode === 'permanent' && !firstReview.permanentAllowed) {
    throw new Error(
      'permanent cleanup is not allowed for this selection; only catalog-safe items can be deleted permanently.',
    )
  }

  // Consume the capability before the first mutation. The model owns the
  // complete selection index while each review and mutation window is bounded.
  webActiveAuthorization = null
  const groupId = `selection-${++webBatchSequence}`
  let outcome: SelectionOutcome = {
    requested: 0,
    processed: 0,
    moved: 0,
    bytesAffected: 0,
    failureCount: 0,
    retryableFailures: 0,
    failures: [],
    skippedCount: 0,
    skipped: [],
    groupId,
    incomplete: false,
    incompleteReason: null,
    warning: null,
  }
  let offset = 0
  let pendingReview: CleanupReviewBatch | null = firstReview
  while (true) {
    let review: CleanupReviewBatch
    try {
      review =
        pendingReview ??
        authorization.model.reviewSelectionChunk(request.selection, offset)
      pendingReview = null
    } catch (error) {
      if (outcome.processed === 0) throw error
      return {
        ...outcome,
        incomplete: true,
        incompleteReason: `Cleanup stopped after ${outcome.processed} of ${outcome.requested} items: ${describeUnknown(error)}`,
      }
    }
    if (review.items.length === 0 && review.nextOffset !== null) {
      throw new Error('Cleanup selection returned an empty non-terminal batch.')
    }
    let batch: BatchOutcome
    try {
      batch = webExecuteAuthorizedBatch(
        authorization,
        review.items,
        request.mode,
        groupId,
      )
    } catch (error) {
      if (outcome.processed === 0) throw error
      return {
        ...outcome,
        incomplete: true,
        incompleteReason: `Cleanup stopped after ${outcome.processed} of ${outcome.requested} items: ${describeUnknown(error)}`,
      }
    }
    outcome = mergeSelectionOutcomes(outcome, {
      requested: review.total,
      processed: review.items.length,
      moved: batch.movedCount,
      bytesAffected: batch.bytesAffected,
      failures: batch.failures,
      failureCount: batch.failureCount,
      retryableFailures: batch.retryableFailures,
      skipped: batch.skipped,
      skippedCount: batch.skippedCount,
      groupId,
      incomplete: false,
      incompleteReason: null,
      warning: null,
    })
    if (review.nextOffset === null) return outcome
    offset = review.nextOffset
  }
}

async function webRetryFailed(
  request: RetryCleanupRequest,
): Promise<SelectionOutcome> {
  const group = webCleanupGroups.get(request.groupId)
  if (group === undefined || group.failedItems.size === 0) {
    throw new Error(
      'retry unavailable: no retryable failures remain for this cleanup group.',
    )
  }
  const authorization = webCurrentAuthorization
  if (authorization === null || authorization.scanId !== request.scanId) {
    throw new Error('retry unavailable: the current scan authority is stale.')
  }

  const items: TriageItem[] = []
  for (const failed of group.failedItems.values()) {
    const item = authorization.model.receipt(failed.path)
    if (
      item === null ||
      item.kind !== failed.kind ||
      !item.deletionAuthorized
    ) {
      throw new Error(
        `retry unavailable: the current scan does not authorize ${failed.path}.`,
      )
    }
    items.push(item)
  }
  const batch = webExecuteAuthorizedBatch(
    authorization,
    items,
    group.mode,
    request.groupId,
  )
  const remainingRetryableFailures = group.failedItems.size
  const nonRetryableFailures = Math.max(
    0,
    batch.failureCount - batch.retryableFailures,
  )
  return {
    requested: items.length,
    processed: items.length,
    moved: batch.movedCount,
    bytesAffected: batch.bytesAffected,
    failures: batch.failures,
    failureCount: nonRetryableFailures + remainingRetryableFailures,
    retryableFailures: remainingRetryableFailures,
    skipped: batch.skipped,
    skippedCount: batch.skippedCount,
    groupId: request.groupId,
    incomplete: false,
    incompleteReason: null,
    warning: null,
  }
}

// ---------- classified triage items ----------

export interface TriageItem extends ClassifiedItem {
  deletionAuthorized: boolean
  categoryLabel: string | null
  costLine: string | null
  vetoes: string[]
  ownerProcessNames: ReadonlyArray<string>
  reviewToken?: string | undefined
}

// ---------- gateway ----------

export type ScanSource =
  | { kind: 'native'; handle: NativeScanHandle; systemInfo: SystemInfo }
  | { kind: 'encoded'; bytes: ArrayBuffer; systemInfo: SystemInfo }
  | { kind: 'decoded'; result: ScanResult; systemInfo: SystemInfo }

export interface ScanGateway {
  kind: 'desktop' | 'web'
  systemInfo(): Promise<SystemInfo>
  scan(
    options: ScanRequest,
    onProgress?: (snapshot: ProgressSnapshot) => void,
  ): Promise<ScanSource>
  refreshAfterMutation?(options: ScanRequest): Promise<ScanSource | null>
  cancel(): Promise<boolean>
  executeBatch(request: CleanupBatchRequest): Promise<BatchOutcome>
  executeSelection(request: CleanupSelectionRequest): Promise<SelectionOutcome>
  retryFailed(request: RetryCleanupRequest): Promise<SelectionOutcome>
  restoreLastCleanup(): Promise<BatchOutcome>
}

export interface GatewayDependencies {
  invoke: typeof invoke
  isTauri: typeof isTauri
  startScan: typeof desktopStart
  refreshScanSubtrees?: typeof desktopRefreshScanSubtrees
  cancelScan: typeof desktopCancel
}

const defaultGatewayDependencies = {
  invoke,
  isTauri,
  startScan: desktopStart,
  refreshScanSubtrees: desktopRefreshScanSubtrees,
  cancelScan: desktopCancel,
} satisfies GatewayDependencies

function validateScanRequestThresholds(options: ScanRequest): void {
  if (
    !Number.isFinite(options.staleDays) ||
    options.staleDays < 1 ||
    options.staleDays > 3_650
  ) {
    throw new Error('Stale threshold must be between 1 and 3,650 days.')
  }
  if (
    !Number.isFinite(options.largeMb) ||
    options.largeMb < 1 ||
    options.largeMb > 1_048_576
  ) {
    throw new Error('Large-file threshold must be between 1 and 1,048,576 MB.')
  }
}

function desktopGateway(dependencies: GatewayDependencies): ScanGateway {
  const refreshSubtrees =
    dependencies.refreshScanSubtrees ?? desktopRefreshScanSubtrees
  return {
    kind: 'desktop',
    systemInfo: () => fetchDesktopSystemInfo(dependencies.invoke),
    async scan(options, onProgress) {
      validateScanRequestThresholds(options)
      const info = await fetchDesktopSystemInfo(dependencies.invoke)
      const handle = await runDesktopEffect(
        dependencies.startScan(
          {
            target: options.target,
            stale_secs: Math.round(options.staleDays) * 86_400,
            large_bytes: Math.round(options.largeMb) * MB,
            preserve_prefixes: scanPreservePrefixes(
              info,
              options.target,
              options.retainAllFiles,
            ),
            home_path: info.homePath,
            now_epoch_secs: info.nowEpochSecs,
          },
          onProgress,
        ),
        'tauri-start-scan',
      )
      return { kind: 'native', handle, systemInfo: info }
    },
    async refreshAfterMutation(options) {
      validateScanRequestThresholds(options)
      const info = await fetchDesktopSystemInfo(dependencies.invoke)
      const handle = await runDesktopEffect(
        refreshSubtrees({
          target: options.target,
          stale_secs: Math.round(options.staleDays) * 86_400,
          large_bytes: Math.round(options.largeMb) * MB,
          preserve_prefixes: scanPreservePrefixes(
            info,
            options.target,
            options.retainAllFiles,
          ),
          home_path: info.homePath,
          now_epoch_secs: info.nowEpochSecs,
        }),
        'tauri-refresh-scan-subtrees',
      )
      if (handle === null) return null
      return { kind: 'native', handle, systemInfo: info }
    },
    cancel: () =>
      runDesktopEffect(dependencies.cancelScan(), 'tauri-cancel-scan'),
    executeBatch: (request) =>
      desktopExecuteBatch(request, dependencies.invoke),
    executeSelection: (request) =>
      desktopExecuteSelection(request, dependencies.invoke),
    retryFailed: (request) => desktopRetryFailed(request, dependencies.invoke),
    restoreLastCleanup: () =>
      runDesktopEffect(
        Effect.tryPromise({
          try: async () =>
            toBatchOutcome(
              decodeBatchOutcomeWire(
                await dependencies.invoke<unknown>('restore_last_cleanup'),
              ),
            ),
          catch: (cause) =>
            new DesktopGatewayError({
              boundary: 'tauri-restore-last-cleanup',
              message: `restore_last_cleanup failed inside the Tauri boundary: ${describeUnknown(cause)}`,
              cause,
            }),
        }),
        'tauri-restore-last-cleanup',
      ),
  }
}

function webGateway(): ScanGateway {
  const mockSync = (): SystemInfo => ({
    homePath: '/Users/demo',
    platform: 'darwin',
    nowEpochSecs: 1_700_000_000,
  })

  return {
    kind: 'web',
    systemInfo: mockSystemInfo,
    scan: async (options, onProgress) => {
      if (webActiveScan !== null) webActiveScan.cancelled = true
      webActiveAuthorization = null
      webCurrentAuthorization = null
      const activeScan = { cancelled: false }
      webActiveScan = activeScan
      let entriesSeen = 0
      try {
        // Simulate a short coalesced progress stream before results land.
        for (let step = 1; step <= 3; step++) {
          await new Promise((resolve) => setTimeout(resolve, 120))
          if (activeScan.cancelled) {
            return {
              kind: 'decoded',
              result: await mockScan(true, entriesSeen),
              systemInfo: mockSync(),
            }
          }
          entriesSeen = step * 50_000
          onProgress?.({
            entriesSeen,
            bytesSeen: step * 100 * MB,
            currentDir: '/Users/demo',
            phase: 'walking',
          })
        }
        const result = await mockScan()
        const info = mockSync()
        const { pack } = resolveRulePack(DEFAULT_RULE_PACK_JSON)
        const authorization =
          result.scanId === null
            ? null
            : {
                scanId: result.scanId,
                model: new PreparedResultModel(result, info, options),
                items: collectWebAuthorization(
                  result.root,
                  webClassifyContext(options),
                  pack,
                ),
              }
        webActiveAuthorization = authorization
        webCurrentAuthorization = authorization
        return {
          kind: 'decoded',
          result,
          systemInfo: info,
        }
      } finally {
        if (webActiveScan === activeScan) webActiveScan = null
      }
    },
    cancel: async () => {
      if (webActiveScan === null) return false
      webActiveScan.cancelled = true
      return true
    },
    executeBatch: webExecuteBatch,
    executeSelection: webExecuteSelection,
    retryFailed: webRetryFailed,
    restoreLastCleanup: async () => {
      const latestGroupId = webTrashBatches.at(-1)?.groupId
      const latest: string[] = []
      while (
        latestGroupId !== undefined &&
        webTrashBatches.at(-1)?.groupId === latestGroupId
      ) {
        const batch = webTrashBatches.pop()
        if (batch === undefined) break
        latest.push(...batch.paths)
      }
      for (const path of latest) webDeletedPaths.delete(path)
      webActiveAuthorization = null
      return {
        movedPaths: latest,
        movedCount: latest.length,
        bytesAffected: 0,
        failures: [],
        failureCount: 0,
        retryableFailures: 0,
        skipped: [],
        skippedCount: 0,
        warning: null,
      }
    },
  }
}

let gatewayPromise: Promise<ScanGateway> | null = null

async function resolveGatewayWith(
  dependencies: GatewayDependencies,
): Promise<ScanGateway> {
  if (!dependencies.isTauri()) return webGateway()
  await fetchDesktopSystemInfo(dependencies.invoke)
  return desktopGateway(dependencies)
}

/** Resolve the best available gateway once per session, retrying after failure. */
export function resolveGateway(
  dependencies: GatewayDependencies = defaultGatewayDependencies,
): Promise<ScanGateway> {
  if (dependencies !== defaultGatewayDependencies) {
    return resolveGatewayWith(dependencies)
  }
  if (gatewayPromise === null) {
    gatewayPromise = resolveGatewayWith(dependencies).catch((error) => {
      gatewayPromise = null
      throw error
    })
  }
  return gatewayPromise
}
