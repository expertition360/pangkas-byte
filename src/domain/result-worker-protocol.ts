import { Schema } from 'effect'
import type {
  HierarchicalTreemapView,
  TreemapDetail,
} from './hierarchical-treemap'
import type {
  CleanupReviewBatch,
  CleanupReviewCategorySummary,
  CleanupReviewItem,
  ResultFilter,
  ResultPage,
  ResultReadySnapshot,
  ResultSelection,
  ResultSelectionView,
  ResultTreeChildPage,
  ResultTreeChildrenQuery,
  ResultTreeQuery,
  ResultTreeReveal,
  ResultTreeRevealQuery,
  ResultTreeSelectionStatus,
  ResultTreeSelectionView,
  ResultTreeWindow,
} from './result-model'
import type { ScanResult } from './scan-wire'
import type { SystemInfo, TriageItem, UserSettings } from './gateway'

export type ResultWorkerSource =
  | { kind: 'encoded'; bytes: ArrayBuffer }
  | { kind: 'decoded'; result: ScanResult }

export type ResultWorkerCommand =
  | {
      type: 'initialize'
      source: ResultWorkerSource
      info: SystemInfo
      settings: UserSettings
    }
  | {
      type: 'request'
      requestId: number
      operation: 'page'
      filter: ResultFilter
      pageIndex: number
    }
  | {
      type: 'request'
      requestId: number
      operation: 'receipt'
      path: string
    }
  | {
      type: 'request'
      requestId: number
      operation: 'review'
      paths: ReadonlyArray<string>
    }
  | {
      type: 'request'
      requestId: number
      operation: 'reviewChunk'
      paths: ReadonlyArray<string>
      offset: number
    }
  | {
      type: 'request'
      requestId: number
      operation: 'selectionView'
      selection: ResultSelection
      paths: ReadonlyArray<string>
    }
  | {
      type: 'request'
      requestId: number
      operation: 'reviewSelectionChunk'
      selection: ResultSelection
      offset: number
    }
  | {
      type: 'request'
      requestId: number
      operation: 'treemap'
      path: string
      detail: TreemapDetail
    }
  | {
      type: 'request'
      requestId: number
      operation: 'treeWindow'
      query: ResultTreeQuery
    }
  | {
      type: 'request'
      requestId: number
      operation: 'treeChildren'
      query: ResultTreeChildrenQuery
    }
  | {
      type: 'request'
      requestId: number
      operation: 'treeReveal'
      query: ResultTreeRevealQuery
    }
  | {
      type: 'request'
      requestId: number
      operation: 'treeSelection'
      selection: ResultSelection
      paths: ReadonlyArray<string>
    }
  | {
      type: 'request'
      requestId: number
      operation: 'treeSelectionStatuses'
      selection: ResultSelection
      paths: ReadonlyArray<string>
    }

export type ResultWorkerResponse =
  | {
      type: 'activity'
      phase: 'decoding' | 'classifying' | 'preparing'
      processed?: number
      total?: number
    }
  | { type: 'ready'; value: ResultReadySnapshot }
  | {
      type: 'response'
      requestId: number
      operation: 'page'
      value: ResultPage
    }
  | {
      type: 'response'
      requestId: number
      operation: 'receipt'
      value: TriageItem | null
    }
  | {
      type: 'response'
      requestId: number
      operation: 'review'
      value: CleanupReviewItem[]
    }
  | {
      type: 'response'
      requestId: number
      operation: 'reviewChunk'
      value: CleanupReviewBatch
    }
  | {
      type: 'response'
      requestId: number
      operation: 'selectionView'
      value: ResultSelectionView
    }
  | {
      type: 'response'
      requestId: number
      operation: 'reviewSelectionChunk'
      value: CleanupReviewBatch
    }
  | {
      type: 'response'
      requestId: number
      operation: 'treemap'
      value: HierarchicalTreemapView
    }
  | {
      type: 'response'
      requestId: number
      operation: 'treeWindow'
      value: ResultTreeWindow
    }
  | {
      type: 'response'
      requestId: number
      operation: 'treeChildren'
      value: ResultTreeChildPage
    }
  | {
      type: 'response'
      requestId: number
      operation: 'treeReveal'
      value: ResultTreeReveal
    }
  | {
      type: 'response'
      requestId: number
      operation: 'treeSelection'
      value: ResultTreeSelectionView
    }
  | {
      type: 'response'
      requestId: number
      operation: 'treeSelectionStatuses'
      value: ResultTreeSelectionStatus[]
    }
  | { type: 'failure'; requestId?: number; message: string }

const RequestId = Schema.Int.check(Schema.isGreaterThan(0))
const Strings = Schema.Array(Schema.String)
/**
 * Non-negative finite integer byte count. Unlike `Schema.Natural`, which caps
 * at `Number.MAX_SAFE_INTEGER` (~8 PiB), this accepts large sparse files and
 * saturated SQLite rollups up to `i64::MAX` (~8 EiB) while rejecting
 * negatives, fractions, `NaN`, and `Infinity`.
 */
export const ByteCount = Schema.Finite.check(
  Schema.isGreaterThanOrEqualTo(0),
  Schema.makeFilter((value) => Number.isInteger(value), {
    expected: 'an integer byte count',
  }),
)
const AgeBandValue = Schema.Struct({
  files: Schema.Natural,
  bytes: ByteCount,
})
const DirNodeValue = Schema.Struct({
  path: Schema.String,
  logicalBytes: ByteCount,
  allocatedBytes: ByteCount,
  allocatedKnown: Schema.Boolean,
  notableFiles: Schema.Natural,
  directories: Schema.Natural,
  foldedFiles: Schema.Natural,
  foldedBytes: ByteCount,
  ageBands: Schema.Tuple([AgeBandValue, AgeBandValue]),
  unknownGaps: Schema.Natural,
  estimated: Schema.Boolean,
  children: Schema.Array(Schema.Unknown),
})
const GapValue = Schema.Struct({
  path: Schema.String,
  status: Schema.Literals(['permission_denied', 'error', 'skipped']),
})
const ScanResultValue = Schema.Opaque<ScanResult>()(
  Schema.Struct({
    root: DirNodeValue,
    cancelled: Schema.Boolean,
    entriesSeen: Schema.Natural,
    policySkips: Schema.Natural,
    durationMs: Schema.Natural,
    gaps: Schema.Array(GapValue),
    gapOverflow: Schema.Natural,
    scanId: Schema.NullOr(Schema.String),
  }),
)
const ResultRowValue = Schema.Struct({
  path: Schema.String,
  name: Schema.String,
  kind: Schema.Literals(['file', 'dir']),
  deletionAuthorized: Schema.Boolean,
  logicalBytes: ByteCount,
  estimatedCleanupBytes: ByteCount,
  verdict: Schema.Literals(['safe', 'review']),
  large: Schema.Boolean,
  stale: Schema.Boolean,
  reason: Schema.String,
})
const ResultPageValue = Schema.Opaque<ResultPage>()(
  Schema.Struct({
    rows: Schema.mutable(Schema.Array(ResultRowValue)),
    pageIndex: Schema.Natural,
    pageCount: Schema.Natural,
    from: Schema.Natural,
    to: Schema.Natural,
    total: Schema.Natural,
  }),
)
const ResultSelectionValue = Schema.Opaque<ResultSelection>()(
  Schema.Struct({
    matchingFilters: Schema.mutable(
      Schema.Array(
        Schema.Literals(['all', 'safe', 'review', 'large', 'stale']),
      ),
    ),
    includedPaths: Schema.mutable(Schema.Array(Schema.String)),
    excludedPaths: Schema.mutable(Schema.Array(Schema.String)),
  }),
)
const ResultSelectionStatusValue = Schema.Struct({
  path: Schema.String,
  state: Schema.Literals(['selected', 'included', 'unselected']),
  includedByPath: Schema.NullOr(Schema.String),
  includedByName: Schema.NullOr(Schema.String),
})
const ResultSelectionViewValue = Schema.Opaque<ResultSelectionView>()(
  Schema.Struct({
    summary: Schema.Struct({
      selectedCount: Schema.Natural,
      estimatedCleanupBytes: ByteCount,
      folderCount: Schema.Natural,
    }),
    statuses: Schema.mutable(Schema.Array(ResultSelectionStatusValue)),
  }),
)
const ResultTreeRowValue = Schema.Struct({
  path: Schema.String,
  parentPath: Schema.NullOr(Schema.String),
  name: Schema.String,
  kind: Schema.Literals(['file', 'dir']),
  depth: Schema.Natural,
  logicalBytes: ByteCount,
  allocatedBytes: Schema.NullOr(ByteCount),
  allocatedKnown: Schema.Boolean,
  modifiedTime: Schema.NullOr(Schema.Int),
  visible: Schema.Boolean,
  deletionAuthorized: Schema.Boolean,
  selectable: Schema.Boolean,
  contextOnly: Schema.Boolean,
  selectionState: Schema.Literals([
    'selected',
    'included',
    'unselected',
    'mixed',
  ]),
  includedByPath: Schema.NullOr(Schema.String),
  includedByName: Schema.NullOr(Schema.String),
  estimatedCleanupBytes: ByteCount,
  verdict: Schema.Literals(['safe', 'review']),
  large: Schema.Boolean,
  stale: Schema.Boolean,
  reason: Schema.String,
  hasChildren: Schema.Boolean,
  childrenComplete: Schema.Boolean,
  omittedChildrenCount: Schema.NullOr(Schema.Natural),
  omittedChildrenBytes: Schema.NullOr(ByteCount),
  omissionReason: Schema.NullOr(
    Schema.Literals(['folded', 'unattributed', 'incomplete']),
  ),
  directoryComplete: Schema.Boolean,
  estimated: Schema.Boolean,
  unknownGaps: Schema.Natural,
  notableFiles: Schema.Natural,
  directories: Schema.Natural,
  foldedFiles: Schema.Natural,
  foldedBytes: ByteCount,
  percentOfParent: Schema.NullOr(Schema.Finite),
  isSymlink: Schema.Boolean,
  duplicateLink: Schema.Boolean,
  countsTowardUnique: Schema.Boolean,
})
const ResultTreeChildRowValue = Schema.Struct({
  path: Schema.String,
  parentPath: Schema.NullOr(Schema.String),
  name: Schema.String,
  kind: Schema.Literals(['file', 'dir']),
  depth: Schema.Natural,
  logicalBytes: ByteCount,
  allocatedBytes: Schema.NullOr(ByteCount),
  allocatedKnown: Schema.Boolean,
  modifiedTime: Schema.NullOr(Schema.Int),
  visible: Schema.Boolean,
  deletionAuthorized: Schema.Boolean,
  selectable: Schema.Boolean,
  contextOnly: Schema.Boolean,
  estimatedCleanupBytes: ByteCount,
  verdict: Schema.Literals(['safe', 'review']),
  large: Schema.Boolean,
  stale: Schema.Boolean,
  reason: Schema.String,
  hasChildren: Schema.Boolean,
  childrenComplete: Schema.Boolean,
  omittedChildrenCount: Schema.NullOr(Schema.Natural),
  omittedChildrenBytes: Schema.NullOr(ByteCount),
  omissionReason: Schema.NullOr(
    Schema.Literals(['folded', 'unattributed', 'incomplete']),
  ),
  directoryComplete: Schema.Boolean,
  estimated: Schema.Boolean,
  unknownGaps: Schema.Natural,
  notableFiles: Schema.Natural,
  directories: Schema.Natural,
  foldedFiles: Schema.Natural,
  foldedBytes: ByteCount,
  percentOfParent: Schema.NullOr(Schema.Finite),
  isSymlink: Schema.Boolean,
  duplicateLink: Schema.Boolean,
  countsTowardUnique: Schema.Boolean,
})
const ResultTreeChildrenQueryValue = Schema.Opaque<ResultTreeChildrenQuery>()(
  Schema.Struct({
    parentPath: Schema.String,
    filter: Schema.Literals(['all', 'safe', 'review', 'large', 'stale']),
    pageIndex: Schema.Natural,
    sort: Schema.optional(Schema.Literal('bytesDescNameAsc')),
  }),
)
const ResultTreeChildPageValue = Schema.Opaque<ResultTreeChildPage>()(
  Schema.Struct({
    parentPath: Schema.String,
    parent: ResultTreeChildRowValue,
    rows: Schema.mutable(Schema.Array(ResultTreeChildRowValue)),
    filter: Schema.Literals(['all', 'safe', 'review', 'large', 'stale']),
    pageIndex: Schema.Natural,
    pageCount: Schema.Natural,
    from: Schema.Natural,
    to: Schema.Natural,
    total: Schema.Natural,
  }),
)
const ResultTreeRevealQueryValue = Schema.Opaque<ResultTreeRevealQuery>()(
  Schema.Struct({
    path: Schema.String,
    filter: Schema.Literals(['all', 'safe', 'review', 'large', 'stale']),
  }),
)
const ResultTreeSelectionStatusValue = Schema.Struct({
  path: Schema.String,
  state: Schema.Literals(['selected', 'included', 'unselected', 'mixed']),
  includedByPath: Schema.NullOr(Schema.String),
  includedByName: Schema.NullOr(Schema.String),
})
const ResultTreeSelectionViewValue = Schema.Opaque<ResultTreeSelectionView>()(
  Schema.Struct({
    summary: Schema.Struct({
      selectedCount: Schema.Natural,
      estimatedCleanupBytes: ByteCount,
      folderCount: Schema.Natural,
    }),
    statuses: Schema.mutable(Schema.Array(ResultTreeSelectionStatusValue)),
  }),
)
const ResultTreeRevealValue = Schema.Struct({
  path: Schema.String,
  ancestorPaths: Schema.mutable(Schema.Array(Schema.String)),
  relativeIndex: Schema.NullOr(Schema.Natural),
  visibleIndex: Schema.NullOr(Schema.Natural),
})
const ResultTreeWindowValue = Schema.Opaque<ResultTreeWindow>()(
  Schema.Struct({
    root: ResultTreeRowValue,
    rows: Schema.mutable(Schema.Array(ResultTreeRowValue)),
    filter: Schema.Literals(['all', 'safe', 'review', 'large', 'stale']),
    expandedPaths: Schema.mutable(Schema.Array(Schema.String)),
    pageIndex: Schema.Natural,
    pageCount: Schema.Natural,
    from: Schema.Natural,
    to: Schema.Natural,
    total: Schema.Natural,
    reveal: Schema.NullOr(ResultTreeRevealValue),
  }),
)
const ResultTreeQueryValue = Schema.Opaque<ResultTreeQuery>()(
  Schema.Struct({
    filter: Schema.Literals(['all', 'safe', 'review', 'large', 'stale']),
    expandedPaths: Strings,
    pageIndex: Schema.Natural,
    selection: ResultSelectionValue,
    revealPath: Schema.optional(Schema.NullOr(Schema.String)),
  }),
)
const TreemapCellValue = Schema.Struct({
  path: Schema.String,
  parentPath: Schema.String,
  name: Schema.String,
  kind: Schema.Literals(['dir', 'file', 'aggregate']),
  logicalBytes: ByteCount,
  depth: Schema.Natural,
  verdict: Schema.Literals(['safe', 'review', 'other']),
  hasChildren: Schema.Boolean,
  x: Schema.Finite,
  y: Schema.Finite,
  width: Schema.Finite,
  height: Schema.Finite,
})
const HierarchicalTreemapValue = Schema.Opaque<HierarchicalTreemapView>()(
  Schema.Struct({
    rootPath: Schema.String,
    rootName: Schema.String,
    logicalBytes: ByteCount,
    detail: Schema.Literals(['low', 'medium', 'high']),
    cells: Schema.mutable(Schema.Array(TreemapCellValue)),
    ancestors: Schema.mutable(
      Schema.Array(Schema.Struct({ path: Schema.String, name: Schema.String })),
    ),
    hiddenItems: Schema.Natural,
  }),
)
const ResultSummaryValue = Schema.Struct({
  total: Schema.Natural,
  safe: Schema.Natural,
  review: Schema.Natural,
  large: Schema.Natural,
  stale: Schema.Natural,
})
const ResultReadySnapshotValue = Schema.Opaque<ResultReadySnapshot>()(
  Schema.Struct({
    scanId: Schema.NullOr(Schema.String),
    summary: ResultSummaryValue,
    page: ResultPageValue,
    treemap: HierarchicalTreemapValue,
    gaps: Schema.mutable(Schema.Array(GapValue)),
    gapTotal: Schema.Natural,
    unknownGapTotal: Schema.Natural,
    policySkips: Schema.Natural,
    cancelled: Schema.Boolean,
    incomplete: Schema.Boolean,
  }),
)
const TriageItemFields = {
  path: Schema.String,
  name: Schema.String,
  kind: Schema.Literals(['file', 'dir']),
  deletionAuthorized: Schema.Boolean,
  logicalBytes: ByteCount,
  modifiedTime: Schema.NullOr(Schema.Int),
  receipt: Schema.Struct({
    verdict: Schema.Literals(['safe', 'review']),
    score: Schema.Finite,
    flags: Schema.Struct({ large: Schema.Boolean, stale: Schema.Boolean }),
    signals: Schema.Array(Schema.Unknown),
    vetoes: Schema.Array(Schema.String),
    category: Schema.optional(Schema.Unknown),
    ownerProcessNames: Schema.Array(Schema.String),
  }),
  categoryLabel: Schema.NullOr(Schema.String),
  costLine: Schema.NullOr(Schema.String),
  vetoes: Schema.Array(Schema.String),
  ownerProcessNames: Schema.Array(Schema.String),
  reviewToken: Schema.optional(Schema.String),
}
const TriageItemValue = Schema.Opaque<TriageItem>()(
  Schema.Struct(TriageItemFields),
)
const CleanupReviewItemValue = Schema.Opaque<CleanupReviewItem>()(
  Schema.Struct({
    ...TriageItemFields,
    estimatedCleanupBytes: ByteCount,
  }),
)
const CleanupReviewCategorySummaryValue =
  Schema.Opaque<CleanupReviewCategorySummary>()(
    Schema.Struct({
      label: Schema.String,
      isCategorized: Schema.Boolean,
      verdict: Schema.Literals(['safe', 'review']),
      count: Schema.Natural,
      estimatedBytes: ByteCount,
    }),
  )
const CleanupReviewBatchValue = Schema.Opaque<CleanupReviewBatch>()(
  Schema.Struct({
    items: Schema.mutable(Schema.Array(CleanupReviewItemValue)),
    offset: Schema.Natural,
    nextOffset: Schema.NullOr(Schema.Natural),
    total: Schema.Natural,
    requestedPaths: Schema.Natural,
    estimatedBytes: ByteCount,
    hasReviewItems: Schema.Boolean,
    permanentAllowed: Schema.Boolean,
    categories: Schema.mutable(Schema.Array(CleanupReviewCategorySummaryValue)),
    reviewToken: Schema.optional(Schema.String),
  }),
)

/** Decoders shared by the disk-backed native result adapter. */
export const decodeResultReadySnapshot = Schema.decodeUnknownSync(
  ResultReadySnapshotValue,
)
export const decodeResultPage = Schema.decodeUnknownSync(ResultPageValue)
export const decodeResultSelectionView = Schema.decodeUnknownSync(
  ResultSelectionViewValue,
)
export const decodeTriageItem = Schema.decodeUnknownSync(
  Schema.NullOr(TriageItemValue),
)
export const decodeCleanupReviewItems = Schema.decodeUnknownSync(
  Schema.mutable(Schema.Array(CleanupReviewItemValue)),
)
export const decodeCleanupReviewBatch = Schema.decodeUnknownSync(
  CleanupReviewBatchValue,
)
export const decodeHierarchicalTreemapView = Schema.decodeUnknownSync(
  HierarchicalTreemapValue,
)
export const decodeResultTreeWindow = Schema.decodeUnknownSync(
  ResultTreeWindowValue,
)
export const decodeResultTreeChildPage = Schema.decodeUnknownSync(
  ResultTreeChildPageValue,
)
export const decodeResultTreeReveal = Schema.decodeUnknownSync(
  ResultTreeRevealValue,
)
export const decodeResultTreeSelectionView = Schema.decodeUnknownSync(
  ResultTreeSelectionViewValue,
)
export const decodeResultTreeSelectionStatuses = Schema.decodeUnknownSync(
  Schema.mutable(Schema.Array(ResultTreeSelectionStatusValue)),
)

const ResultWorkerCommandSchema = Schema.Union([
  Schema.Struct({
    type: Schema.Literal('initialize'),
    source: Schema.Union([
      Schema.Struct({
        kind: Schema.Literal('encoded'),
        bytes: Schema.instanceOf(ArrayBuffer),
      }),
      Schema.Struct({
        kind: Schema.Literal('decoded'),
        result: ScanResultValue,
      }),
    ]),
    info: Schema.Struct({
      homePath: Schema.String,
      platform: Schema.Literals(['darwin', 'linux', 'win32']),
      nowEpochSecs: Schema.Int,
      sandboxed: Schema.optional(Schema.Boolean),
      grantedRoots: Schema.optional(Schema.Array(Schema.String)),
    }),
    settings: Schema.Struct({
      staleDays: Schema.Finite,
      largeMb: Schema.Finite,
    }),
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('page'),
    filter: Schema.Literals(['all', 'safe', 'review', 'large', 'stale']),
    pageIndex: Schema.Int,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('receipt'),
    path: Schema.String,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('review'),
    paths: Strings,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('reviewChunk'),
    paths: Strings,
    offset: Schema.Natural,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('selectionView'),
    selection: ResultSelectionValue,
    paths: Strings,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('reviewSelectionChunk'),
    selection: ResultSelectionValue,
    offset: Schema.Natural,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('treemap'),
    path: Schema.String,
    detail: Schema.Literals(['low', 'medium', 'high']),
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('treeWindow'),
    query: ResultTreeQueryValue,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('treeChildren'),
    query: ResultTreeChildrenQueryValue,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('treeReveal'),
    query: ResultTreeRevealQueryValue,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('treeSelection'),
    selection: ResultSelectionValue,
    paths: Strings,
  }),
  Schema.Struct({
    type: Schema.Literal('request'),
    requestId: RequestId,
    operation: Schema.Literal('treeSelectionStatuses'),
    selection: ResultSelectionValue,
    paths: Strings,
  }),
])

const ResultWorkerResponseSchema = Schema.Union([
  Schema.Struct({
    type: Schema.Literal('activity'),
    phase: Schema.Literals(['decoding', 'classifying', 'preparing']),
    processed: Schema.optional(Schema.Natural),
    total: Schema.optional(Schema.Natural),
  }),
  Schema.Struct({
    type: Schema.Literal('ready'),
    value: ResultReadySnapshotValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('page'),
    value: ResultPageValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('receipt'),
    value: Schema.NullOr(TriageItemValue),
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('review'),
    value: Schema.mutable(Schema.Array(CleanupReviewItemValue)),
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('reviewChunk'),
    value: CleanupReviewBatchValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('selectionView'),
    value: ResultSelectionViewValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('reviewSelectionChunk'),
    value: CleanupReviewBatchValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('treemap'),
    value: HierarchicalTreemapValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('treeWindow'),
    value: ResultTreeWindowValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('treeChildren'),
    value: ResultTreeChildPageValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('treeReveal'),
    value: ResultTreeRevealValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('treeSelection'),
    value: ResultTreeSelectionViewValue,
  }),
  Schema.Struct({
    type: Schema.Literal('response'),
    requestId: RequestId,
    operation: Schema.Literal('treeSelectionStatuses'),
    value: Schema.mutable(Schema.Array(ResultTreeSelectionStatusValue)),
  }),
  Schema.Struct({
    type: Schema.Literal('failure'),
    requestId: Schema.optional(RequestId),
    message: Schema.String,
  }),
])

export const decodeResultWorkerCommand = Schema.decodeUnknownSync(
  ResultWorkerCommandSchema,
)
export const decodeResultWorkerResponse = Schema.decodeUnknownSync(
  ResultWorkerResponseSchema,
)
export const decodeResultWorkerRequestIdentity = Schema.decodeUnknownOption(
  Schema.Struct({ requestId: RequestId }),
)
