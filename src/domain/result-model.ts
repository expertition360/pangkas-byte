/**
 * Worker-owned result model.
 *
 * React receives only one bounded page, one bounded hierarchical treemap, and
 * requested receipts. The complete compact index stays off the UI thread.
 */

import {
  classifyItem,
  costLineFor,
  isPermanentSafeReceipt,
  isProtectedForDeletion,
  type ClassifyContext,
  type Receipt,
} from './classifier'
import {
  buildHierarchicalTreemap,
  type HierarchicalTreemapCell,
  type HierarchicalTreemapView,
  type TreemapDetail,
} from './hierarchical-treemap'
import { resolveRulePack, DEFAULT_RULE_PACK_JSON } from './rule-pack'
import type { DirNode, Gap, ScanResult } from './scan-wire'
import type { SystemInfo, TriageItem, UserSettings } from './gateway'
import { RESULTS_PAGE_SIZE } from './results-window'

const MB = 1024 * 1024
const { pack } = resolveRulePack(DEFAULT_RULE_PACK_JSON)
/** Maximum cleanup items materialized in one worker response. */
export const CLEANUP_REVIEW_BATCH_SIZE = RESULTS_PAGE_SIZE
/** The traversal depth limit protects workers from malformed cyclic trees. */
export const MAX_RESULT_TREE_DEPTH = 16_384

export type ResultFilter = 'all' | 'safe' | 'review' | 'large' | 'stale'

export interface ResultRow {
  path: string
  name: string
  kind: 'file' | 'dir'
  deletionAuthorized: boolean
  logicalBytes: number
  estimatedCleanupBytes: number
  verdict: 'safe' | 'review'
  large: boolean
  stale: boolean
  reason: string
}

export interface ResultPage {
  rows: ResultRow[]
  pageIndex: number
  pageCount: number
  from: number
  to: number
  total: number
}

/** Keep synthetic treemap aggregate cells out of bounded selection queries. */
export function resultSelectionStatusPaths(
  rows: ReadonlyArray<Pick<ResultRow, 'path'>>,
  cells: ReadonlyArray<Pick<HierarchicalTreemapCell, 'path' | 'kind'>>,
): string[] {
  const paths = new Set(rows.map((row) => row.path))
  for (const cell of cells) {
    if (cell.kind !== 'aggregate') paths.add(cell.path)
  }
  return [...paths]
}

/**
 * Compact cleanup selection state. Filter clauses are frozen at the moment
 * the user selects all matching results; page navigation never changes them.
 */
export interface ResultSelection {
  matchingFilters: ReadonlyArray<ResultFilter>
  includedPaths: ReadonlyArray<string>
  excludedPaths: ReadonlyArray<string>
}

export type ResultSelectionStatusState = 'selected' | 'included' | 'unselected'

export interface ResultSelectionStatus {
  path: string
  state: ResultSelectionStatusState
  includedByPath: string | null
  includedByName: string | null
}

export interface ResultSelectionSummary {
  /** Number of non-overlapping cleanup roots, not every descendant. */
  selectedCount: number
  estimatedCleanupBytes: number
  folderCount: number
}

export interface ResultSelectionView {
  summary: ResultSelectionSummary
  /** Statuses are returned only for the bounded paths requested by the UI. */
  statuses: ResultSelectionStatus[]
}

export type ResultTreeSelectionState = ResultSelectionStatusState | 'mixed'

export type ResultTreeOmissionReason = 'folded' | 'unattributed' | 'incomplete'

/** One row in the bounded, parent-first Explorer projection. */
export interface ResultTreeRow {
  path: string
  parentPath: string | null
  name: string
  kind: 'file' | 'dir'
  depth: number
  logicalBytes: number
  allocatedBytes: number | null
  allocatedKnown: boolean
  modifiedTime: number | null
  /** Source visibility used by the legacy result and cleanup contracts. */
  visible: boolean
  deletionAuthorized: boolean
  /** False for ordinary non-visible files, context ancestors, and the root. */
  selectable: boolean
  contextOnly: boolean
  selectionState: ResultTreeSelectionState
  includedByPath: string | null
  includedByName: string | null
  estimatedCleanupBytes: number
  verdict: 'safe' | 'review'
  large: boolean
  stale: boolean
  reason: string
  hasChildren: boolean
  /** Whether every physical child is represented by a queryable tree row. */
  childrenComplete: boolean
  /** Null means the source knows that children are missing but not how many. */
  omittedChildrenCount: number | null
  /** Null means omitted logical bytes are not known without a rescan. */
  omittedChildrenBytes: number | null
  omissionReason: ResultTreeOmissionReason | null
  /** False for a directory whose scan could not prove complete coverage. */
  directoryComplete: boolean
  estimated: boolean
  unknownGaps: number
  notableFiles: number
  directories: number
  foldedFiles: number
  foldedBytes: number
  percentOfParent: number | null
  isSymlink: boolean
  duplicateLink: boolean
  countsTowardUnique: boolean
}

export interface ResultTreeReveal {
  path: string
  /** Root-to-parent paths to add to the expansion set before focusing. */
  ancestorPaths: string[]
  /** Zero-based position among the target parent's filtered children. */
  relativeIndex: number | null
  /** Zero-based position in the current expanded flattened projection. */
  visibleIndex: number | null
}

export interface ResultTreeQuery {
  filter: ResultFilter
  expandedPaths: ReadonlyArray<string>
  pageIndex: number
  selection: ResultSelection
  revealPath?: string | null
}

export interface ResultTreeWindow {
  root: ResultTreeRow
  /** `rows` is bounded to RESULTS_PAGE_SIZE; root is separate metadata. */
  rows: ResultTreeRow[]
  filter: ResultFilter
  expandedPaths: string[]
  pageIndex: number
  pageCount: number
  from: number
  to: number
  total: number
  reveal: ResultTreeReveal | null
}

/** Current sibling order for immutable child pages. */
export type ResultTreeChildSort = 'bytesDescNameAsc'

export interface ResultTreeChildrenQuery {
  parentPath: string
  filter: ResultFilter
  /** Zero-based page of the parent's children visible under the filter. */
  pageIndex: number
  sort?: ResultTreeChildSort
}

/**
 * One immutable child row. Selection state is refreshed separately so a
 * selection change never invalidates the row data.
 */
export type ResultTreeChildRow = Omit<
  ResultTreeRow,
  'selectionState' | 'includedByPath' | 'includedByName'
>

export interface ResultTreeChildPage {
  parentPath: string
  /** Metadata row of parentPath itself; the scan root row for a root query. */
  parent: ResultTreeChildRow
  /** Rows are bounded to RESULTS_PAGE_SIZE. */
  rows: ResultTreeChildRow[]
  filter: ResultFilter
  pageIndex: number
  pageCount: number
  from: number
  to: number
  /** Number of children of parentPath visible under the filter. */
  total: number
}

export interface ResultTreeRevealQuery {
  path: string
  filter: ResultFilter
}

export interface ResultTreeSelectionStatus {
  path: string
  state: ResultTreeSelectionState
  includedByPath: string | null
  includedByName: string | null
}

export interface ResultTreeSelectionView {
  summary: ResultSelectionSummary
  /** Statuses for exactly the requested paths, in request order. */
  statuses: ResultTreeSelectionStatus[]
}

export function emptyResultSelection(): ResultSelection {
  return { matchingFilters: [], includedPaths: [], excludedPaths: [] }
}

function comparableSelectionPath(
  path: string,
  caseInsensitive: boolean,
): string {
  const normalized = path.replaceAll('\\', '/').replace(/\/+$/, '') || '/'
  return caseInsensitive ? normalized.toLowerCase() : normalized
}

export function resultPathContains(
  ancestor: string,
  descendant: string,
  caseInsensitive = false,
): boolean {
  const parent = comparableSelectionPath(ancestor, caseInsensitive)
  const child = comparableSelectionPath(descendant, caseInsensitive)
  return (
    parent === child ||
    (parent === '/' ? child.startsWith('/') : child.startsWith(`${parent}/`))
  )
}

/** True when `descendant` sits inside `ancestor` and is not `ancestor`. */
export function resultPathIsProperDescendant(
  ancestor: string,
  descendant: string,
  caseInsensitive = false,
): boolean {
  const parent = comparableSelectionPath(ancestor, caseInsensitive)
  const child = comparableSelectionPath(descendant, caseInsensitive)
  return (
    parent !== child &&
    resultPathContains(ancestor, descendant, caseInsensitive)
  )
}

function uniqueSelectionPaths(
  paths: ReadonlyArray<string>,
  caseInsensitive: boolean,
): string[] {
  const seen = new Set<string>()
  const unique: string[] = []
  for (const path of paths) {
    const key = comparableSelectionPath(path, caseInsensitive)
    if (seen.has(key)) continue
    seen.add(key)
    unique.push(path)
  }
  return unique
}

function hasComparableAncestor(
  comparableKey: string,
  ancestors: ReadonlySet<string>,
): boolean {
  if (ancestors.has(comparableKey)) return true
  if (comparableKey === '/') return false
  let cursor = comparableKey
  while (true) {
    const slash = cursor.lastIndexOf('/')
    if (slash < 0) return false
    if (slash === 0) return ancestors.has('/')
    cursor = cursor.slice(0, slash)
    if (ancestors.has(cursor)) return true
  }
}

function longestMatchingPrefixLength(
  comparableKey: string,
  candidates: ReadonlySet<string>,
): number {
  if (candidates.size === 0) return -1
  if (candidates.has(comparableKey)) return comparableKey.length
  if (comparableKey === '/') return -1
  let cursor = comparableKey
  while (true) {
    const slash = cursor.lastIndexOf('/')
    if (slash < 0) return -1
    if (slash === 0) return candidates.has('/') ? 1 : -1
    cursor = cursor.slice(0, slash)
    if (candidates.has(cursor)) return cursor.length
  }
}

function normalizeSelectionRoots(
  paths: ReadonlyArray<string>,
  caseInsensitive: boolean,
): string[] {
  const unique = uniqueSelectionPaths(paths, caseInsensitive)
  const keyed = unique.map((path) => ({
    path,
    key: comparableSelectionPath(path, caseInsensitive),
  }))
  keyed.sort((left, right) => {
    const lengthDifference = left.key.length - right.key.length
    return lengthDifference === 0
      ? left.path.localeCompare(right.path)
      : lengthDifference
  })
  const rootKeys = new Set<string>()
  const roots: string[] = []
  for (const item of keyed) {
    if (hasComparableAncestor(item.key, rootKeys)) continue
    rootKeys.add(item.key)
    roots.push(item.path)
  }
  return roots
}

/** Remove duplicate and descendant clauses without materializing result rows. */
export function normalizeResultSelection(
  selection: ResultSelection,
  caseInsensitive = false,
): ResultSelection {
  const filters = [...new Set(selection.matchingFilters)]
  const matchingFilters = filters.includes('all')
    ? (['all'] satisfies ReadonlyArray<ResultFilter>)
    : filters
  return {
    matchingFilters,
    includedPaths: normalizeSelectionRoots(
      selection.includedPaths,
      caseInsensitive,
    ),
    excludedPaths: normalizeSelectionRoots(
      selection.excludedPaths,
      caseInsensitive,
    ),
  }
}

export function includeResultPath(
  selection: ResultSelection,
  path: string,
  caseInsensitive = false,
): ResultSelection {
  return normalizeResultSelection(
    {
      ...selection,
      includedPaths: [...selection.includedPaths, path],
      excludedPaths: selection.excludedPaths.filter(
        (excludedPath) =>
          !resultPathContains(path, excludedPath, caseInsensitive),
      ),
    },
    caseInsensitive,
  )
}

/** Exclude a subtree so a frozen matching filter cannot select it again. */
export function excludeResultPath(
  selection: ResultSelection,
  path: string,
  caseInsensitive = false,
): ResultSelection {
  const nextIncluded = selection.includedPaths.filter(
    (includedPath) =>
      !resultPathContains(path, includedPath, caseInsensitive) &&
      !resultPathContains(includedPath, path, caseInsensitive),
  )
  if (selection.matchingFilters.length === 0 && nextIncluded.length === 0) {
    return emptyResultSelection()
  }
  return normalizeResultSelection(
    {
      ...selection,
      includedPaths: nextIncluded,
      excludedPaths: [...selection.excludedPaths, path],
    },
    caseInsensitive,
  )
}

/** Deselect one direct root without removing nested explicit selections. */
export function deselectResultPath(
  selection: ResultSelection,
  path: string,
  caseInsensitive = false,
): ResultSelection {
  const targetKey = comparableSelectionPath(path, caseInsensitive)
  const nextIncluded = selection.includedPaths.filter(
    (includedPath) =>
      comparableSelectionPath(includedPath, caseInsensitive) !== targetKey,
  )
  if (selection.matchingFilters.length === 0 && nextIncluded.length === 0) {
    return emptyResultSelection()
  }
  return normalizeResultSelection(
    {
      ...selection,
      includedPaths: nextIncluded,
      excludedPaths: [...selection.excludedPaths, path],
    },
    caseInsensitive,
  )
}

export function includeMatchingFilter(
  selection: ResultSelection,
  filter: ResultFilter,
  caseInsensitive = false,
): ResultSelection {
  const scopeAlreadySelected =
    filter === 'all' ||
    selection.matchingFilters.length === 0 ||
    selection.matchingFilters.includes(filter) ||
    selection.matchingFilters.includes('all')
  return normalizeResultSelection(
    {
      ...selection,
      matchingFilters: [...selection.matchingFilters, filter],
      excludedPaths: scopeAlreadySelected ? [] : selection.excludedPaths,
    },
    caseInsensitive,
  )
}

/** Remove one matching-filter clause and any explicit paths cleared with it. */
export function removeMatchingFilter(
  selection: ResultSelection,
  filter: ResultFilter,
  caseInsensitive = false,
  clearIncludedPaths: ReadonlyArray<string> = [],
): ResultSelection {
  const nextFilters = selection.matchingFilters.filter(
    (active) => active !== filter && active !== 'all',
  )
  const clearedKeys = new Set(
    clearIncludedPaths.map((path) =>
      comparableSelectionPath(path, caseInsensitive),
    ),
  )
  const nextIncluded =
    clearedKeys.size === 0
      ? selection.includedPaths
      : selection.includedPaths.filter(
          (path) =>
            !clearedKeys.has(comparableSelectionPath(path, caseInsensitive)),
        )
  if (nextFilters.length === 0 && nextIncluded.length === 0) {
    return emptyResultSelection()
  }
  return normalizeResultSelection(
    {
      matchingFilters: nextFilters,
      includedPaths: nextIncluded,
      excludedPaths: nextFilters.length === 0 ? [] : selection.excludedPaths,
    },
    caseInsensitive,
  )
}

export interface ResultSummary {
  total: number
  safe: number
  review: number
  large: number
  stale: number
}

export interface ResultReadySnapshot {
  scanId: string | null
  summary: ResultSummary
  page: ResultPage
  treemap: HierarchicalTreemapView
  gaps: Gap[]
  gapTotal: number
  unknownGapTotal: number
  policySkips: number
  cancelled: boolean
  incomplete: boolean
}

export interface CleanupReviewItem extends TriageItem {
  /** Lower bound after accounting for hardlinks that may survive elsewhere. */
  estimatedCleanupBytes: number
}

export interface CleanupReviewCategorySummary {
  label: string
  isCategorized: boolean
  verdict: 'safe' | 'review'
  count: number
  estimatedBytes: number
}

export interface CleanupReviewBatch {
  items: CleanupReviewItem[]
  offset: number
  /** Use this offset with the same path set. Null means the review is complete. */
  nextOffset: number | null
  total: number
  requestedPaths: number
  estimatedBytes: number
  hasReviewItems: boolean
  /** True only when every selected root and its subtree are eligible for permanent deletion. */
  permanentAllowed: boolean
  /** Full-selection category totals across every normalized root, not just the active chunk. */
  categories: CleanupReviewCategorySummary[]
  /** One-shot backend review confirmation token issued on offset 0. */
  reviewToken?: string | undefined
}

interface ResultRecord {
  path: string
  kind: 'file' | 'dir'
  visible: boolean
  deletionAuthorized: boolean
  permanentSafe: boolean
  categoryLabel: string | null
  logicalBytes: number
  allocatedBytes: number | null
  allocatedKnown: boolean
  modifiedTime: number | null
  verdict: 'safe' | 'review'
  large: boolean
  stale: boolean
  cleanupBytes: number
  directoryComplete: boolean
  estimated: boolean
  unknownGaps: number
  notableFiles: number
  directories: number
  foldedFiles: number
  foldedBytes: number
  isSymlink: boolean
  duplicateLink: boolean
  countsTowardUnique: boolean
}

interface SelectionEvaluation {
  selected: Set<number>
  roots: Set<number>
  mixed: Set<number>
  summary: ResultSelectionSummary
}

interface TreeProjectionRow {
  record: ResultRecord
  parentPath: string
  parentLogicalBytes: number
  depth: number
  contextOnly: boolean
  selectionState: ResultTreeSelectionState
  includedByPath: string | null
  hasChildren: boolean
}

interface TreeProjection {
  rows: TreeProjectionRow[]
  total: number
  revealIndex: number | null
}

interface TreeTraversalFrame {
  parentPath: string
  parentLogicalBytes: number
  depth: number
  children: ReadonlyArray<ResultRecord>
  nextChild: number
}

interface TreeChildRowContext {
  parentPath: string | null
  depth: number
  contextOnly: boolean
  hasChildren: boolean
  parentLogicalBytes: number | null
}

interface TreeOmission {
  childrenComplete: boolean
  omittedChildrenCount: number | null
  omittedChildrenBytes: number | null
  omissionReason: ResultTreeOmissionReason | null
}

function pathName(path: string): string {
  const normalized = path.replaceAll('\\', '/')
  return normalized.split('/').filter(Boolean).pop() ?? path
}

const resultTreeTextEncoder = new TextEncoder()

/** Compare UTF-8 bytes so browser and Rust sibling order is identical. */
function compareUtf8(left: string, right: string): number {
  const length = Math.min(left.length, right.length)
  for (let index = 0; index < length; index += 1) {
    const leftCode = left.charCodeAt(index)
    const rightCode = right.charCodeAt(index)
    if (leftCode === rightCode) continue
    if (leftCode < 0x80 && rightCode < 0x80) {
      return leftCode - rightCode
    }
    const sliceStart =
      index > 0 &&
      left.charCodeAt(index - 1) >= 0xd800 &&
      left.charCodeAt(index - 1) <= 0xdbff
        ? index - 1
        : index
    const leftBytes = resultTreeTextEncoder.encode(left.slice(sliceStart))
    const rightBytes = resultTreeTextEncoder.encode(right.slice(sliceStart))
    const byteLength = Math.min(leftBytes.length, rightBytes.length)
    for (let byteIndex = 0; byteIndex < byteLength; byteIndex += 1) {
      const difference = leftBytes[byteIndex] - rightBytes[byteIndex]
      if (difference !== 0) return difference
    }
    return leftBytes.length - rightBytes.length
  }
  return left.length - right.length
}

export function compareResultTreeSiblingNames(
  leftName: string,
  rightName: string,
): number {
  return compareUtf8(leftName, rightName)
}

function compareTreeRecords(left: ResultRecord, right: ResultRecord): number {
  if (left.logicalBytes !== right.logicalBytes) {
    return right.logicalBytes > left.logicalBytes ? 1 : -1
  }
  const nameDifference = compareUtf8(pathName(left.path), pathName(right.path))
  return nameDifference === 0
    ? compareUtf8(left.path, right.path)
    : nameDifference
}

function reasonFor(receipt: Receipt, costLine: string | null): string {
  if (receipt.vetoes.length > 0) {
    return `held back: ${receipt.vetoes.join('; ')}`
  }
  if (receipt.category !== undefined && costLine !== null) {
    return `${receipt.category.label}: ${costLine}`
  }
  if (receipt.signals.length > 0) {
    return receipt.signals.map((signal) => signal.label).join(' · ')
  }
  return 'No category matched. Inspect before cleaning.'
}

export class PreparedResultModel {
  readonly scanId: string | null
  readonly summary: ResultSummary
  readonly gaps: Gap[]
  readonly gapTotal: number
  readonly unknownGapTotal: number
  readonly policySkips: number
  readonly cancelled: boolean
  readonly incomplete: boolean

  private readonly records: ResultRecord[]
  private readonly allIds: number[]
  private readonly byPath: Map<string, number>
  private readonly classifyContext: ClassifyContext
  private readonly caseInsensitive: boolean
  private readonly scanRoot: DirNode
  private readonly rootRecord: ResultRecord
  private readonly treeSelectionAuthorized: boolean
  private readonly directories: Map<string, DirNode>
  private readonly parents: Map<string, string | null>
  private readonly childrenByParent: Map<string, ResultRecord[]>
  private readonly reviewAncestors: Set<number>
  private readonly visiblePathsCache = new Map<
    ResultFilter,
    Set<string> | null
  >()
  private readonly selectionCache = new Map<string, SelectionEvaluation>()
  private readonly treemapCache = new Map<string, HierarchicalTreemapView>()

  constructor(
    result: ScanResult,
    info: SystemInfo,
    settings: UserSettings,
    onClassified?: (processed: number, total: number) => void,
  ) {
    this.scanId = result.scanId
    this.caseInsensitive =
      info.platform === 'win32' || info.platform === 'darwin'
    this.classifyContext = {
      homePath: info.homePath,
      platform: info.platform,
      nowEpochSecs: info.nowEpochSecs,
      staleSecs: settings.staleDays * 86_400,
      largeBytes: settings.largeMb * MB,
    }
    this.records = []
    this.byPath = new Map()
    this.scanRoot = result.root
    const sourceComplete = !result.cancelled && result.scanId !== null
    this.treeSelectionAuthorized = sourceComplete
    this.rootRecord = {
      path: result.root.path,
      kind: 'dir',
      visible: false,
      deletionAuthorized: false,
      permanentSafe: false,
      categoryLabel: null,
      logicalBytes: result.root.logicalBytes,
      allocatedBytes: result.root.allocatedKnown
        ? result.root.allocatedBytes
        : null,
      allocatedKnown: result.root.allocatedKnown,
      modifiedTime: null,
      verdict: 'review',
      large: false,
      stale: false,
      cleanupBytes: result.root.logicalBytes,
      directoryComplete: sourceComplete && result.root.unknownGaps === 0,
      estimated: result.root.estimated,
      unknownGaps: result.root.unknownGaps,
      notableFiles: result.root.notableFiles,
      directories: result.root.directories,
      foldedFiles: result.root.foldedFiles,
      foldedBytes: result.root.foldedBytes,
      isSymlink: false,
      duplicateLink: false,
      countsTowardUnique: true,
    }
    this.directories = new Map([[result.root.path, result.root]])
    this.parents = new Map([[result.root.path, null]])
    this.childrenByParent = new Map()

    const estimatedTotal = result.root.directories + result.root.notableFiles
    const stack: DirNode[] = [result.root]
    let processed = 0

    while (stack.length > 0) {
      const dir = stack.pop()
      if (dir === undefined) break
      for (const child of dir.children) {
        const source = child.kind === 'dir' ? child.dir : child.file
        const kind = child.kind === 'dir' ? 'dir' : 'file'
        const modifiedTime =
          child.kind === 'dir' ? null : child.file.modifiedTime
        const receipt = classifyItem(
          {
            path: source.path,
            logicalBytes: source.logicalBytes,
            modifiedTime,
            isDir: child.kind === 'dir',
          },
          this.classifyContext,
          pack,
        )
        const protectedForDeletion = isProtectedForDeletion(
          source.path,
          child.kind === 'dir',
          this.classifyContext,
          pack,
        )
        const record: ResultRecord = {
          path: source.path,
          kind,
          visible: true,
          deletionAuthorized: !protectedForDeletion,
          permanentSafe:
            !protectedForDeletion && isPermanentSafeReceipt(receipt),
          categoryLabel: receipt.category?.label ?? null,
          logicalBytes: source.logicalBytes,
          allocatedBytes:
            child.kind === 'dir'
              ? child.dir.allocatedKnown
                ? child.dir.allocatedBytes
                : null
              : child.file.allocatedBytes,
          allocatedKnown:
            child.kind === 'dir'
              ? child.dir.allocatedKnown
              : child.file.allocatedBytes !== null,
          modifiedTime,
          verdict: receipt.verdict,
          large: receipt.flags.large,
          stale: receipt.flags.stale,
          cleanupBytes:
            child.kind === 'dir' || child.file.countsTowardUnique
              ? source.logicalBytes
              : 0,
          directoryComplete:
            child.kind === 'dir'
              ? sourceComplete && child.dir.unknownGaps === 0
              : true,
          estimated: child.kind === 'dir' ? child.dir.estimated : false,
          unknownGaps: child.kind === 'dir' ? child.dir.unknownGaps : 0,
          notableFiles: child.kind === 'dir' ? child.dir.notableFiles : 1,
          directories: child.kind === 'dir' ? child.dir.directories : 0,
          foldedFiles: child.kind === 'dir' ? child.dir.foldedFiles : 0,
          foldedBytes: child.kind === 'dir' ? child.dir.foldedBytes : 0,
          isSymlink: child.kind === 'file' && child.file.isSymlink,
          duplicateLink: child.kind === 'file' && child.file.duplicateLink,
          countsTowardUnique:
            child.kind === 'dir' || child.file.countsTowardUnique,
        }
        const id = this.records.length
        this.records.push(record)
        this.byPath.set(record.path, id)
        this.parents.set(record.path, dir.path)
        const siblings = this.childrenByParent.get(dir.path)
        if (siblings === undefined)
          this.childrenByParent.set(dir.path, [record])
        else siblings.push(record)
        processed += 1

        if (child.kind === 'dir') {
          this.directories.set(child.dir.path, child.dir)
          stack.push(child.dir)
        }
        if (processed % 2_048 === 0) {
          onClassified?.(processed, estimatedTotal)
        }
      }
    }
    onClassified?.(processed, estimatedTotal)

    for (const siblings of this.childrenByParent.values()) {
      siblings.sort(compareTreeRecords)
    }

    this.allIds = this.records.map((_, index) => index)
    this.allIds.sort((left, right) => {
      const byteDifference =
        this.records[right].logicalBytes - this.records[left].logicalBytes
      return byteDifference === 0
        ? this.records[left].path.localeCompare(this.records[right].path)
        : byteDifference
    })
    let safe = 0
    let review = 0
    let large = 0
    let stale = 0
    this.reviewAncestors = new Set()
    for (const record of this.records) {
      if (record.verdict === 'safe') {
        safe += 1
      } else {
        review += 1
        let parentPath = this.parents.get(record.path) ?? null
        while (parentPath !== null && parentPath !== this.scanRoot.path) {
          const parentId = this.byPath.get(parentPath)
          if (parentId === undefined || this.reviewAncestors.has(parentId)) {
            break
          }
          this.reviewAncestors.add(parentId)
          parentPath = this.parents.get(parentPath) ?? null
        }
      }
      if (record.large) large += 1
      if (record.stale) stale += 1
    }
    this.summary = {
      total: this.allIds.length,
      safe,
      review,
      large,
      stale,
    }
    this.gaps = result.gaps.slice(0, RESULTS_PAGE_SIZE)
    this.policySkips = result.policySkips
    this.cancelled = result.cancelled
    this.unknownGapTotal = Math.max(
      result.root.unknownGaps,
      result.gaps.length + result.gapOverflow,
    )
    this.gapTotal = this.unknownGapTotal
    // The scan lifecycle marks only cancellation as incomplete. Encountered
    // unknowns remain separately visible through unknownGapTotal.
    this.incomplete = this.cancelled
  }

  page(filter: ResultFilter, requestedPage: number): ResultPage {
    if (!Number.isSafeInteger(requestedPage)) {
      throw new Error('Result page index must be an integer.')
    }
    const total = filter === 'all' ? this.summary.total : this.summary[filter]
    const pageCount = Math.max(1, Math.ceil(total / RESULTS_PAGE_SIZE))
    const pageIndex = Math.min(Math.max(0, requestedPage), pageCount - 1)
    const start = pageIndex * RESULTS_PAGE_SIZE
    const rows: ResultRow[] = []
    let matched = 0
    for (const id of this.allIds) {
      const record = this.records[id]
      if (!this.matchesFilter(record, filter)) continue
      if (matched >= start && rows.length < RESULTS_PAGE_SIZE) {
        rows.push(this.toRow(record))
      }
      matched += 1
      if (rows.length === RESULTS_PAGE_SIZE) break
    }
    return {
      rows,
      pageIndex,
      pageCount,
      from: total === 0 ? 0 : start + 1,
      to: start + rows.length,
      total,
    }
  }

  receipt(path: string): TriageItem | null {
    const id = this.byPath.get(path)
    if (id === undefined) return null
    return this.toTriageItem(this.records[id])
  }

  /** True when the path itself or any materialized descendant is review-first. */
  hasReviewInSubtree(path: string): boolean {
    const id = this.byPath.get(path)
    if (id === undefined) return false
    return this.records[id].verdict === 'review' || this.reviewAncestors.has(id)
  }

  /** True when the path is catalog-safe for permanent deletion. */
  isPermanentSafe(path: string): boolean {
    const id = this.byPath.get(path)
    if (id === undefined) return false
    return (
      this.records[id].deletionAuthorized &&
      this.records[id].permanentSafe &&
      !this.reviewAncestors.has(id)
    )
  }

  review(paths: ReadonlyArray<string>): CleanupReviewItem[] {
    const ids = this.normalizedReviewIds(paths)
    if (ids.length > CLEANUP_REVIEW_BATCH_SIZE) {
      throw new Error(
        `Cleanup review has ${ids.length} items after normalization; request batches of at most ${CLEANUP_REVIEW_BATCH_SIZE}.`,
      )
    }
    return ids.map((id) => this.toCleanupReviewItem(this.records[id]))
  }

  /**
   * Materialize one bounded cleanup-review batch. Callers must continue with
   * nextOffset until it is null before submitting destructive work.
   */
  reviewChunk(
    paths: ReadonlyArray<string>,
    requestedOffset: number,
  ): CleanupReviewBatch {
    if (!Number.isSafeInteger(requestedOffset) || requestedOffset < 0) {
      throw new Error('Cleanup review offset must be a non-negative integer.')
    }
    const ids = this.normalizedReviewIds(paths)
    const offset = Math.min(requestedOffset, ids.length)
    const itemIds = ids.slice(offset, offset + CLEANUP_REVIEW_BATCH_SIZE)
    const items = itemIds.map((id) =>
      this.toCleanupReviewItem(this.records[id]),
    )
    const next = offset + items.length
    const hasReviewItems = ids.some(
      (id) =>
        this.records[id].verdict === 'review' || this.reviewAncestors.has(id),
    )
    const permanentAllowed =
      ids.length > 0 &&
      !hasReviewItems &&
      ids.every(
        (id) =>
          this.records[id].deletionAuthorized && this.records[id].permanentSafe,
      )
    return {
      items,
      offset,
      nextOffset: next < ids.length ? next : null,
      total: ids.length,
      requestedPaths: paths.length,
      estimatedBytes: ids.reduce(
        (total, id) => total + this.cleanupEstimate(this.records[id]),
        0,
      ),
      hasReviewItems,
      permanentAllowed,
      categories: this.summarizeReviewCategories(ids),
    }
  }

  selectionView(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): ResultSelectionView {
    const evaluation = this.evaluateSelection(selection)
    return {
      summary: evaluation.summary,
      statuses: paths.map((path) => {
        const id = this.byPath.get(path)
        if (id === undefined || !evaluation.selected.has(id)) {
          return {
            path,
            state: 'unselected',
            includedByPath: null,
            includedByName: null,
          }
        }
        const rootId = this.selectionRootFor(
          id,
          evaluation.selected,
          evaluation.roots,
        )
        if (rootId === undefined || rootId === id) {
          return {
            path,
            state: 'selected',
            includedByPath: null,
            includedByName: null,
          }
        }
        const includedByPath = this.records[rootId].path
        return {
          path,
          state: 'included',
          includedByPath,
          includedByName: pathName(includedByPath),
        }
      }),
    }
  }

  treeWindow(query: ResultTreeQuery): ResultTreeWindow {
    if (!Number.isSafeInteger(query.pageIndex)) {
      throw new Error('Result tree page index must be an integer.')
    }
    const expandedPaths = new Set<string>()
    for (const path of query.expandedPaths) {
      if (path === this.scanRoot.path) continue
      const record = this.validateTreePath(path, true)
      expandedPaths.add(record.path)
    }
    const normalizedExpandedPaths = [...expandedPaths].sort(compareUtf8)
    const visiblePaths = this.treeVisiblePaths(query.filter)
    const evaluation = this.evaluateSelection(query.selection)
    const requestedReveal =
      query.revealPath === undefined || query.revealPath === null
        ? null
        : this.validateTreePath(query.revealPath, false)

    const requestedPage = Math.max(0, query.pageIndex)
    let projection = this.collectTreeProjection(
      query.filter,
      expandedPaths,
      visiblePaths,
      evaluation,
      requestedPage,
      requestedReveal?.path ?? null,
    )
    const pageCount = Math.max(
      1,
      Math.ceil(projection.total / RESULTS_PAGE_SIZE),
    )
    const pageIndex = Math.min(requestedPage, pageCount - 1)
    if (pageIndex !== requestedPage) {
      projection = this.collectTreeProjection(
        query.filter,
        expandedPaths,
        visiblePaths,
        evaluation,
        pageIndex,
        requestedReveal?.path ?? null,
      )
    }

    const rootChildren = this.filteredTreeChildren(
      this.scanRoot.path,
      visiblePaths,
    )
    const rootSelectionState: ResultTreeSelectionState =
      this.treeSelectionAuthorized && evaluation.selected.size > 0
        ? 'mixed'
        : 'unselected'
    const root = this.toTreeRow(
      this.rootRecord,
      null,
      0,
      true,
      rootSelectionState,
      null,
      rootChildren.length > 0,
    )
    const rows = projection.rows.map((item) =>
      this.toTreeRow(
        item.record,
        item.parentPath,
        item.depth,
        item.contextOnly,
        item.selectionState,
        item.includedByPath,
        item.hasChildren,
        item.parentLogicalBytes,
      ),
    )

    const reveal =
      requestedReveal === null
        ? null
        : {
            path: requestedReveal.path,
            ancestorPaths: this.treeAncestors(requestedReveal.path),
            relativeIndex: this.treeRelativeIndex(
              requestedReveal,
              visiblePaths,
            ),
            visibleIndex: projection.revealIndex,
          }
    return {
      root,
      rows,
      filter: query.filter,
      expandedPaths: normalizedExpandedPaths,
      pageIndex,
      pageCount,
      from: projection.total === 0 ? 0 : pageIndex * RESULTS_PAGE_SIZE + 1,
      to: pageIndex * RESULTS_PAGE_SIZE + rows.length,
      total: projection.total,
      reveal,
    }
  }

  /**
   * One immutable page of a folder's children under a filter. Child data does
   * not depend on selection, so callers can cache it across selection changes.
   */
  treeChildren(query: ResultTreeChildrenQuery): ResultTreeChildPage {
    if (!Number.isSafeInteger(query.pageIndex)) {
      throw new Error('Result tree page index must be an integer.')
    }
    const parent = this.validateTreePath(query.parentPath, true)
    const visiblePaths = this.treeVisiblePaths(query.filter)
    const children = this.filteredTreeChildren(parent.path, visiblePaths)
    const total = children.length
    const pageCount = Math.max(1, Math.ceil(total / RESULTS_PAGE_SIZE))
    const pageIndex = Math.min(Math.max(0, query.pageIndex), pageCount - 1)
    const start = pageIndex * RESULTS_PAGE_SIZE
    const parentDepth = this.treeDepth(parent.path)
    const parentPath = this.parents.get(parent.path) ?? null
    const parentLogicalBytes =
      parentPath === null ? null : this.recordForPath(parentPath).logicalBytes
    const rows = children
      .slice(start, start + RESULTS_PAGE_SIZE)
      .map((record) =>
        this.toTreeChildRow(record, {
          parentPath: parent.path,
          depth: parentDepth + 1,
          contextOnly:
            visiblePaths !== null && !this.matchesFilter(record, query.filter),
          hasChildren:
            this.filteredTreeChildren(record.path, visiblePaths).length > 0,
          parentLogicalBytes: parent.logicalBytes,
        }),
      )
    const parentRow = this.toTreeChildRow(parent, {
      parentPath,
      depth: parentDepth,
      contextOnly:
        parent.path === this.scanRoot.path ||
        (visiblePaths !== null && !this.matchesFilter(parent, query.filter)),
      hasChildren: children.length > 0,
      parentLogicalBytes,
    })
    return {
      parentPath: parent.path,
      parent: parentRow,
      rows,
      filter: query.filter,
      pageIndex,
      pageCount,
      from: total === 0 ? 0 : start + 1,
      to: start + rows.length,
      total,
    }
  }

  /**
   * Authoritative selection statuses for bounded paths. This is the only
   * source of selection state for cached child rows; a stale status view is
   * never reused for a different selection.
   */
  treeSelection(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): ResultTreeSelectionView {
    const evaluation = this.evaluateSelection(selection)
    return {
      summary: evaluation.summary,
      statuses: paths.map((path) =>
        this.treeSelectionStatusForPath(path, evaluation),
      ),
    }
  }

  /**
   * Authoritative selection statuses without the global summary. Callers use
   * this when they only refresh per-path state and already hold an exact
   * summary for the selection identity.
   */
  treeSelectionStatuses(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): ResultTreeSelectionStatus[] {
    const evaluation = this.evaluateSelection(selection)
    return paths.map((path) =>
      this.treeSelectionStatusForPath(path, evaluation),
    )
  }

  /**
   * Ancestry and sibling position for a reveal target. The caller's own
   * projection supplies `visibleIndex`; this method leaves it null.
   */
  treeReveal(query: ResultTreeRevealQuery): ResultTreeReveal {
    const record = this.validateTreePath(query.path, false)
    const visiblePaths = this.treeVisiblePaths(query.filter)
    return {
      path: record.path,
      ancestorPaths: this.treeAncestors(record.path),
      relativeIndex: this.treeRelativeIndex(record, visiblePaths),
      visibleIndex: null,
    }
  }

  /** Materialize every selected root in bounded review chunks. */
  reviewSelectionChunk(
    selection: ResultSelection,
    requestedOffset: number,
  ): CleanupReviewBatch {
    if (!Number.isSafeInteger(requestedOffset) || requestedOffset < 0) {
      throw new Error('Cleanup review offset must be a non-negative integer.')
    }
    const normalized = normalizeResultSelection(selection, this.caseInsensitive)
    const evaluation = this.evaluateSelection(normalized)
    const ids = [...evaluation.roots].sort((left, right) => {
      const byteDifference =
        this.records[right].cleanupBytes - this.records[left].cleanupBytes
      return byteDifference === 0
        ? this.records[left].path.localeCompare(this.records[right].path)
        : byteDifference
    })
    const offset = Math.min(requestedOffset, ids.length)
    const itemIds = ids.slice(offset, offset + CLEANUP_REVIEW_BATCH_SIZE)
    const items = itemIds.map((id) =>
      this.toCleanupReviewItem(this.records[id]),
    )
    const hasReviewItems = ids.some(
      (id) =>
        this.records[id].verdict === 'review' || this.reviewAncestors.has(id),
    )
    const permanentAllowed =
      ids.length > 0 &&
      !hasReviewItems &&
      ids.every(
        (id) =>
          this.records[id].deletionAuthorized && this.records[id].permanentSafe,
      )
    return {
      items,
      offset,
      nextOffset:
        offset + items.length < ids.length ? offset + items.length : null,
      total: ids.length,
      requestedPaths: normalized.includedPaths.length,
      estimatedBytes: evaluation.summary.estimatedCleanupBytes,
      hasReviewItems,
      permanentAllowed,
      categories: this.summarizeReviewCategories(ids),
    }
  }

  treemap(path: string, detail: TreemapDetail): HierarchicalTreemapView {
    const cacheKey = `${path}\u0000${detail}`
    const cached = this.treemapCache.get(cacheKey)
    if (cached !== undefined) {
      this.treemapCache.delete(cacheKey)
      this.treemapCache.set(cacheKey, cached)
      return cached
    }
    const view = buildHierarchicalTreemap(
      {
        scanRoot: this.scanRoot,
        directories: this.directories,
        parents: this.parents,
      },
      path,
      detail,
      (itemPath) => {
        const id = this.byPath.get(itemPath)
        return id === undefined ? 'other' : this.records[id].verdict
      },
    )
    if (this.treemapCache.size >= 12) {
      const oldestKey = this.treemapCache.keys().next().value
      if (oldestKey !== undefined) this.treemapCache.delete(oldestKey)
    }
    this.treemapCache.set(cacheKey, view)
    return view
  }

  ready(): ResultReadySnapshot {
    return {
      scanId: this.scanId,
      summary: this.summary,
      page: this.page('all', 0),
      treemap: this.treemap(this.scanRoot.path, 'medium'),
      gaps: this.gaps,
      gapTotal: this.gapTotal,
      unknownGapTotal: this.unknownGapTotal,
      policySkips: this.policySkips,
      cancelled: this.cancelled,
      incomplete: this.incomplete,
    }
  }

  private matchesFilter(record: ResultRecord, filter: ResultFilter): boolean {
    switch (filter) {
      case 'all':
        return true
      case 'safe':
      case 'review':
        return record.verdict === filter
      case 'large':
        return record.large
      case 'stale':
        return record.stale
    }
  }

  private validateTreePath(path: string, directoryOnly: boolean): ResultRecord {
    if (path.length === 0)
      throw new Error('Result tree path must not be empty.')
    if (path === this.scanRoot.path) return this.rootRecord
    const id = this.byPath.get(path)
    if (id === undefined) {
      throw new Error(`Result tree path is outside the scanned result: ${path}`)
    }
    const record = this.records[id]
    if (directoryOnly && record.kind !== 'dir') {
      throw new Error(`Result tree expansion path is not a directory: ${path}`)
    }
    this.validateTreeAncestry(path)
    return record
  }

  private validateTreeAncestry(path: string): void {
    let cursor = path
    const seen = new Set<string>()
    for (let depth = 0; depth <= MAX_RESULT_TREE_DEPTH; depth += 1) {
      if (cursor === this.scanRoot.path) return
      if (seen.has(cursor)) {
        throw new Error(`Result tree contains a parent cycle at: ${cursor}`)
      }
      seen.add(cursor)
      if (!this.byPath.has(cursor)) {
        throw new Error(`Result tree parent is missing for: ${cursor}`)
      }
      const parentPath = this.parents.get(cursor)
      if (parentPath === undefined || parentPath === null) {
        throw new Error(`Result tree path is detached from its root: ${cursor}`)
      }
      if (
        parentPath !== this.scanRoot.path &&
        !this.directories.has(parentPath)
      ) {
        throw new Error(`Result tree parent is not a directory: ${parentPath}`)
      }
      cursor = parentPath
    }
    throw new Error(
      `Result tree path exceeds the maximum depth of ${MAX_RESULT_TREE_DEPTH}.`,
    )
  }

  private treeVisiblePaths(filter: ResultFilter): Set<string> | null {
    if (filter === 'all') return null
    const cached = this.visiblePathsCache.get(filter)
    if (cached !== undefined) return cached
    const visiblePaths = new Set<string>()
    for (const record of this.records) {
      if (!record.visible || !this.matchesFilter(record, filter)) continue
      visiblePaths.add(record.path)
      let parentPath = this.parents.get(record.path) ?? null
      while (parentPath !== null && parentPath !== this.scanRoot.path) {
        if (visiblePaths.has(parentPath)) break
        visiblePaths.add(parentPath)
        parentPath = this.parents.get(parentPath) ?? null
      }
    }
    this.visiblePathsCache.set(filter, visiblePaths)
    return visiblePaths
  }

  private filteredTreeChildren(
    parentPath: string,
    visiblePaths: Set<string> | null,
  ): ReadonlyArray<ResultRecord> {
    const children = this.childrenByParent.get(parentPath) ?? []
    if (visiblePaths === null) return children
    return children.filter((record) => visiblePaths.has(record.path))
  }

  private treeOmission(record: ResultRecord): TreeOmission {
    if (record.kind !== 'dir') {
      return {
        childrenComplete: true,
        omittedChildrenCount: 0,
        omittedChildrenBytes: 0,
        omissionReason: null,
      }
    }
    const directory = this.directories.get(record.path)
    if (directory === undefined) {
      throw new Error(`Result tree directory is missing: ${record.path}`)
    }

    let representedLogicalBytes = 0
    let descendantFoldedFiles = 0
    let descendantFoldedBytes = 0
    for (const child of directory.children) {
      if (child.kind === 'dir') {
        representedLogicalBytes += child.dir.logicalBytes
        descendantFoldedFiles += child.dir.foldedFiles
        descendantFoldedBytes += child.dir.foldedBytes
      } else if (child.file.countsTowardUnique) {
        representedLogicalBytes += child.file.logicalBytes
      }
    }
    const omittedChildrenCount = record.foldedFiles - descendantFoldedFiles
    const omittedChildrenBytes = record.foldedBytes - descendantFoldedBytes
    const unattributedBytes =
      record.logicalBytes - representedLogicalBytes - omittedChildrenBytes
    if (
      omittedChildrenCount < 0 ||
      omittedChildrenBytes < 0 ||
      unattributedBytes < 0
    ) {
      throw new Error(`Result tree rollup is inconsistent for: ${record.path}`)
    }

    if (!record.directoryComplete) {
      return {
        childrenComplete: false,
        omittedChildrenCount: null,
        omittedChildrenBytes: null,
        omissionReason: 'incomplete',
      }
    }
    if (omittedChildrenCount > 0) {
      return {
        childrenComplete: false,
        omittedChildrenCount,
        omittedChildrenBytes: omittedChildrenBytes + unattributedBytes,
        omissionReason: 'folded',
      }
    }
    if (unattributedBytes > 0) {
      return {
        childrenComplete: false,
        omittedChildrenCount: null,
        omittedChildrenBytes: unattributedBytes,
        omissionReason: 'unattributed',
      }
    }
    return {
      childrenComplete: true,
      omittedChildrenCount: 0,
      omittedChildrenBytes: 0,
      omissionReason: null,
    }
  }

  private treeSelectionStatusForPath(
    path: string,
    evaluation: SelectionEvaluation,
  ): ResultTreeSelectionStatus {
    if (path === this.scanRoot.path) {
      // The scan root is not part of the record map. Its row state is the
      // whole-selection aggregate, matching treeWindow's root row.
      return {
        path,
        state:
          this.treeSelectionAuthorized && evaluation.selected.size > 0
            ? 'mixed'
            : 'unselected',
        includedByPath: null,
        includedByName: null,
      }
    }
    const id = this.byPath.get(path)
    if (id === undefined) {
      return {
        path,
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      }
    }
    return this.treeSelectionStatus(path, id, evaluation)
  }

  private treeSelectionStatus(
    path: string,
    id: number,
    evaluation: SelectionEvaluation,
  ): ResultTreeSelectionStatus {
    if (!this.treeSelectionAuthorized) {
      return {
        path,
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      }
    }
    if (evaluation.mixed.has(id)) {
      return {
        path,
        state: 'mixed',
        includedByPath: null,
        includedByName: null,
      }
    }
    if (!evaluation.selected.has(id)) {
      return {
        path,
        state: 'unselected',
        includedByPath: null,
        includedByName: null,
      }
    }
    const rootId = this.selectionRootFor(
      id,
      evaluation.selected,
      evaluation.roots,
    )
    if (rootId === undefined || rootId === id) {
      return {
        path,
        state: 'selected',
        includedByPath: null,
        includedByName: null,
      }
    }
    const includedByPath = this.records[rootId].path
    return {
      path,
      state: 'included',
      includedByPath,
      includedByName: pathName(includedByPath),
    }
  }

  private treeSelectionInfo(
    id: number,
    evaluation: SelectionEvaluation,
  ): Pick<TreeProjectionRow, 'selectionState' | 'includedByPath'> {
    const status = this.treeSelectionStatus(
      this.records[id].path,
      id,
      evaluation,
    )
    return {
      selectionState: status.state,
      includedByPath: status.includedByPath,
    }
  }

  private treeDepth(path: string): number {
    let depth = 0
    let cursor = path
    while (cursor !== this.scanRoot.path) {
      const parentPath = this.parents.get(cursor)
      if (parentPath === undefined || parentPath === null) {
        throw new Error(`Result tree path is detached from its root: ${cursor}`)
      }
      depth += 1
      if (depth > MAX_RESULT_TREE_DEPTH) {
        throw new Error(
          `Result tree exceeds the maximum depth of ${MAX_RESULT_TREE_DEPTH}.`,
        )
      }
      cursor = parentPath
    }
    return depth
  }

  private recordForPath(path: string): ResultRecord {
    if (path === this.scanRoot.path) return this.rootRecord
    const id = this.byPath.get(path)
    if (id === undefined) {
      throw new Error(`Result tree record is not indexed: ${path}`)
    }
    return this.records[id]
  }

  private collectTreeProjection(
    queryFilter: ResultFilter,
    expandedPaths: ReadonlySet<string>,
    visiblePaths: Set<string> | null,
    evaluation: SelectionEvaluation,
    pageIndex: number,
    revealPath: string | null,
  ): TreeProjection {
    const pageStart = pageIndex * RESULTS_PAGE_SIZE
    if (!Number.isSafeInteger(pageStart)) {
      throw new Error('Result tree page index is too large.')
    }
    const pageEnd = pageStart + RESULTS_PAGE_SIZE
    const rootChildren = this.filteredTreeChildren(
      this.scanRoot.path,
      visiblePaths,
    )
    const stack: TreeTraversalFrame[] = [
      {
        parentPath: this.scanRoot.path,
        parentLogicalBytes: this.rootRecord.logicalBytes,
        depth: 0,
        children: rootChildren,
        nextChild: 0,
      },
    ]
    const rows: TreeProjectionRow[] = []
    let total = 0
    let revealIndex: number | null = null

    while (stack.length > 0) {
      const frame = stack.at(-1)
      if (frame === undefined) break
      const record = frame.children[frame.nextChild]
      if (record === undefined) {
        stack.pop()
        continue
      }
      frame.nextChild += 1
      const id = this.byPath.get(record.path)
      if (id === undefined) {
        throw new Error(`Result tree record is not indexed: ${record.path}`)
      }
      const rowDepth = frame.depth + 1
      const children = this.filteredTreeChildren(record.path, visiblePaths)
      const selection = this.treeSelectionInfo(id, evaluation)
      const contextOnly =
        visiblePaths !== null && !this.matchesFilter(record, queryFilter)
      const hasChildren = children.length > 0
      if (revealPath === record.path) revealIndex = total
      if (total >= pageStart && total < pageEnd) {
        rows.push({
          record,
          parentPath: frame.parentPath,
          parentLogicalBytes: frame.parentLogicalBytes,
          depth: rowDepth,
          contextOnly,
          selectionState: selection.selectionState,
          includedByPath: selection.includedByPath,
          hasChildren,
        })
      }
      total += 1

      if (record.kind === 'dir' && expandedPaths.has(record.path)) {
        if (rowDepth >= MAX_RESULT_TREE_DEPTH) {
          throw new Error(
            `Result tree exceeds the maximum depth of ${MAX_RESULT_TREE_DEPTH}.`,
          )
        }
        if (children.length > 0) {
          stack.push({
            parentPath: record.path,
            parentLogicalBytes: record.logicalBytes,
            depth: rowDepth,
            children,
            nextChild: 0,
          })
        }
      }
    }
    return { rows, total, revealIndex }
  }

  private treeAncestors(path: string): string[] {
    if (path === this.scanRoot.path) return []
    const ancestors: string[] = []
    let cursor = path
    while (cursor !== this.scanRoot.path) {
      const parentPath = this.parents.get(cursor)
      if (parentPath === undefined || parentPath === null) {
        throw new Error(`Result tree path is detached from its root: ${cursor}`)
      }
      ancestors.push(parentPath)
      cursor = parentPath
    }
    return ancestors.reverse()
  }

  private treeRelativeIndex(
    record: ResultRecord,
    visiblePaths: Set<string> | null,
  ): number | null {
    if (record.path === this.scanRoot.path) return null
    if (visiblePaths !== null && !visiblePaths.has(record.path)) return null
    const parentPath = this.parents.get(record.path)
    if (parentPath === undefined || parentPath === null) return null
    const siblings = this.filteredTreeChildren(parentPath, visiblePaths)
    const index = siblings.findIndex((sibling) => sibling.path === record.path)
    return index < 0 ? null : index
  }

  private toTreeRow(
    record: ResultRecord,
    parentPath: string | null,
    depth: number,
    contextOnly: boolean,
    selectionState: ResultTreeSelectionState,
    includedByPath: string | null,
    hasChildren: boolean,
    parentLogicalBytes: number | null = null,
  ): ResultTreeRow {
    return {
      ...this.toTreeChildRow(record, {
        parentPath,
        depth,
        contextOnly,
        hasChildren,
        parentLogicalBytes,
      }),
      selectionState,
      includedByPath,
      includedByName: includedByPath === null ? null : pathName(includedByPath),
    }
  }

  private toTreeChildRow(
    record: ResultRecord,
    context: TreeChildRowContext,
  ): ResultTreeChildRow {
    const receipt = this.classify(record)
    const omission = this.treeOmission(record)
    const selectable =
      context.parentPath !== null &&
      record.visible &&
      record.deletionAuthorized &&
      this.treeSelectionAuthorized &&
      !context.contextOnly
    return {
      path: record.path,
      parentPath: context.parentPath,
      name: pathName(record.path),
      kind: record.kind,
      depth: context.depth,
      logicalBytes: record.logicalBytes,
      allocatedBytes: record.allocatedBytes,
      allocatedKnown: record.allocatedKnown,
      modifiedTime: record.modifiedTime,
      visible: record.visible,
      deletionAuthorized:
        record.deletionAuthorized && this.treeSelectionAuthorized,
      selectable,
      contextOnly: context.contextOnly,
      estimatedCleanupBytes: record.cleanupBytes,
      verdict: record.verdict,
      large: record.large,
      stale: record.stale,
      reason: reasonFor(receipt, costLineFor(receipt, pack)),
      hasChildren: context.hasChildren,
      childrenComplete: omission.childrenComplete,
      omittedChildrenCount: omission.omittedChildrenCount,
      omittedChildrenBytes: omission.omittedChildrenBytes,
      omissionReason: omission.omissionReason,
      directoryComplete: record.directoryComplete,
      estimated: record.estimated,
      unknownGaps: record.unknownGaps,
      notableFiles: record.notableFiles,
      directories: record.directories,
      foldedFiles: record.foldedFiles,
      foldedBytes: record.foldedBytes,
      percentOfParent:
        context.parentLogicalBytes === null || context.parentLogicalBytes <= 0
          ? null
          : (record.logicalBytes / context.parentLogicalBytes) * 100,
      isSymlink: record.isSymlink,
      duplicateLink: record.duplicateLink,
      countsTowardUnique: record.countsTowardUnique,
    }
  }

  private toRow(record: ResultRecord): ResultRow {
    const receipt = this.classify(record)
    return {
      path: record.path,
      name: pathName(record.path),
      kind: record.kind,
      deletionAuthorized: record.deletionAuthorized,
      logicalBytes: record.logicalBytes,
      estimatedCleanupBytes: record.cleanupBytes,
      verdict: record.verdict,
      large: record.large,
      stale: record.stale,
      reason: reasonFor(receipt, costLineFor(receipt, pack)),
    }
  }

  private classify(record: ResultRecord): Receipt {
    return classifyItem(
      {
        path: record.path,
        logicalBytes: record.logicalBytes,
        modifiedTime: record.modifiedTime,
        isDir: record.kind === 'dir',
      },
      this.classifyContext,
      pack,
    )
  }

  private toTriageItem(record: ResultRecord): TriageItem {
    const receipt = this.classify(record)
    return {
      path: record.path,
      name: pathName(record.path),
      kind: record.kind,
      deletionAuthorized: record.deletionAuthorized,
      logicalBytes: record.logicalBytes,
      modifiedTime: record.modifiedTime,
      receipt,
      categoryLabel: receipt.category?.label ?? null,
      costLine: costLineFor(receipt, pack),
      vetoes: receipt.vetoes,
      ownerProcessNames: receipt.ownerProcessNames,
    }
  }

  private cleanupEstimate(record: ResultRecord): number {
    return record.cleanupBytes
  }

  private evaluateSelection(selection: ResultSelection): SelectionEvaluation {
    const normalized = normalizeResultSelection(selection, this.caseInsensitive)
    const cacheKey = JSON.stringify([
      [...normalized.matchingFilters].sort(),
      normalized.includedPaths,
      normalized.excludedPaths,
    ])
    const cached = this.selectionCache.get(cacheKey)
    if (cached !== undefined) {
      this.selectionCache.delete(cacheKey)
      this.selectionCache.set(cacheKey, cached)
      return cached
    }

    const includedKeys = new Set(
      normalized.includedPaths.map((path) =>
        comparableSelectionPath(path, this.caseInsensitive),
      ),
    )
    const excludedKeys = new Set(
      normalized.excludedPaths.map((path) =>
        comparableSelectionPath(path, this.caseInsensitive),
      ),
    )
    const hasFilters = normalized.matchingFilters.length > 0
    const candidateSelected = new Set<number>()
    if (includedKeys.size > 0 || hasFilters) {
      for (const [id, record] of this.records.entries()) {
        if (!record.deletionAuthorized) continue
        const comparable = comparableSelectionPath(
          record.path,
          this.caseInsensitive,
        )
        const includeLength = longestMatchingPrefixLength(
          comparable,
          includedKeys,
        )
        const excludeLength = longestMatchingPrefixLength(
          comparable,
          excludedKeys,
        )
        if (includeLength >= 0 || excludeLength >= 0) {
          if (includeLength > excludeLength) candidateSelected.add(id)
          continue
        }
        if (
          hasFilters &&
          normalized.matchingFilters.some((filter) =>
            this.matchesSelectionFilter(record, filter),
          )
        ) {
          candidateSelected.add(id)
        }
      }
    }

    const hasUnselectedDescendant = new Set<number>()
    if (candidateSelected.size > 0) {
      for (const [id, record] of this.records.entries()) {
        if (!record.deletionAuthorized || candidateSelected.has(id)) continue
        let parentPath = this.parents.get(record.path) ?? null
        while (parentPath !== null) {
          const parentId = this.byPath.get(parentPath)
          if (parentId === undefined) break
          if (hasUnselectedDescendant.has(parentId)) break
          hasUnselectedDescendant.add(parentId)
          parentPath = this.parents.get(parentPath) ?? null
        }
      }
      if (excludedKeys.size > 0) {
        for (const id of candidateSelected) {
          const record = this.records[id]
          if (record.kind !== 'dir' || hasUnselectedDescendant.has(id)) continue
          if (record.foldedFiles === 0 && record.directoryComplete) continue
          if (
            normalized.excludedPaths.some((excludedPath) =>
              resultPathIsProperDescendant(
                record.path,
                excludedPath,
                this.caseInsensitive,
              ),
            )
          ) {
            hasUnselectedDescendant.add(id)
          }
        }
      }
    }

    // Never emit a directory as a cleanup root when any descendant is excluded
    // or unselected; promote its fully-selected children instead.
    const selected = new Set<number>()
    for (const id of candidateSelected) {
      if (this.records[id].kind === 'dir' && hasUnselectedDescendant.has(id)) {
        continue
      }
      selected.add(id)
    }

    const roots = new Set<number>()
    for (const id of selected) {
      let parentPath = this.parents.get(this.records[id].path) ?? null
      let covered = false
      while (parentPath !== null) {
        const parentId = this.byPath.get(parentPath)
        if (parentId !== undefined && selected.has(parentId)) {
          covered = true
          break
        }
        parentPath = this.parents.get(parentPath) ?? null
      }
      if (!covered) roots.add(id)
    }

    const hasSelectedDescendant = new Set<number>()
    for (const id of selected) {
      let parentPath = this.parents.get(this.records[id].path) ?? null
      while (parentPath !== null) {
        const parentId = this.byPath.get(parentPath)
        if (parentId === undefined || hasSelectedDescendant.has(parentId)) {
          break
        }
        hasSelectedDescendant.add(parentId)
        parentPath = this.parents.get(parentPath) ?? null
      }
    }
    const mixed = new Set<number>()
    for (const id of hasSelectedDescendant) {
      if (this.records[id].kind === 'dir' && !selected.has(id)) {
        mixed.add(id)
      }
    }

    let estimatedCleanupBytes = 0
    let folderCount = 0
    for (const id of roots) {
      const record = this.records[id]
      estimatedCleanupBytes += record.cleanupBytes
      if (record.kind === 'dir') folderCount += 1
    }
    const evaluation: SelectionEvaluation = {
      selected,
      roots,
      mixed,
      summary: {
        selectedCount: roots.size,
        estimatedCleanupBytes,
        folderCount,
      },
    }
    if (this.selectionCache.size >= 16) {
      const oldestKey = this.selectionCache.keys().next().value
      if (oldestKey !== undefined) this.selectionCache.delete(oldestKey)
    }
    this.selectionCache.set(cacheKey, evaluation)
    return evaluation
  }

  private selectionRootFor(
    id: number,
    selected: ReadonlySet<number>,
    roots: ReadonlySet<number>,
  ): number | undefined {
    if (roots.has(id)) return id
    let parentPath = this.parents.get(this.records[id].path) ?? null
    while (parentPath !== null) {
      const parentId = this.byPath.get(parentPath)
      if (parentId !== undefined) {
        if (roots.has(parentId)) return parentId
        if (!selected.has(parentId)) return undefined
      }
      parentPath = this.parents.get(parentPath) ?? null
    }
    return undefined
  }

  private matchesSelectionFilter(
    record: ResultRecord,
    filter: ResultFilter,
  ): boolean {
    switch (filter) {
      case 'all':
        return true
      case 'safe':
      case 'review':
        return record.verdict === filter
      case 'large':
        return record.large
      case 'stale':
        return record.stale
    }
  }

  private summarizeReviewCategories(
    ids: ReadonlyArray<number>,
  ): CleanupReviewCategorySummary[] {
    const groups = new Map<string, CleanupReviewCategorySummary>()
    for (const id of ids) {
      const record = this.records[id]
      const isCategorized = record.categoryLabel !== null
      const label = record.categoryLabel ?? 'Uncategorized'
      const verdict = record.verdict
      const key = `${verdict}\u0000${isCategorized ? '1' : '0'}\u0000${label}`
      const current = groups.get(key) ?? {
        label,
        isCategorized,
        verdict,
        count: 0,
        estimatedBytes: 0,
      }
      current.count += 1
      current.estimatedBytes += this.cleanupEstimate(record)
      groups.set(key, current)
    }
    return [...groups.values()].sort((left, right) => {
      const byteDiff = right.estimatedBytes - left.estimatedBytes
      if (byteDiff !== 0) return byteDiff
      const labelDiff = compareUtf8(left.label, right.label)
      return labelDiff === 0
        ? compareUtf8(left.verdict, right.verdict)
        : labelDiff
    })
  }

  private toCleanupReviewItem(record: ResultRecord): CleanupReviewItem {
    return {
      ...this.toTriageItem(record),
      estimatedCleanupBytes: this.cleanupEstimate(record),
    }
  }

  private normalizedReviewIds(paths: ReadonlyArray<string>): number[] {
    const selected = new Set<number>()
    for (const path of paths) {
      const id = this.byPath.get(path)
      if (id !== undefined) selected.add(id)
    }

    const normalized: number[] = []
    for (const id of selected) {
      let parentPath = this.parents.get(this.records[id].path) ?? null
      let coveredByAncestor = false
      while (parentPath !== null) {
        const parentId = this.byPath.get(parentPath)
        if (parentId !== undefined && selected.has(parentId)) {
          coveredByAncestor = true
          break
        }
        parentPath = this.parents.get(parentPath) ?? null
      }
      if (!coveredByAncestor) normalized.push(id)
    }

    return normalized.sort((left, right) => {
      const byteDifference =
        this.records[right].cleanupBytes - this.records[left].cleanupBytes
      return byteDifference === 0
        ? this.records[left].path.localeCompare(this.records[right].path)
        : byteDifference
    })
  }
}
