import { invoke } from '@tauri-apps/api/core'
import { Effect, Schema } from 'effect'
import type {
  CleanupReviewBatch,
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
import type {
  HierarchicalTreemapView,
  TreemapDetail,
} from './hierarchical-treemap'
import {
  decodeCleanupReviewBatch,
  decodeCleanupReviewItems,
  decodeHierarchicalTreemapView,
  decodeResultPage,
  decodeResultReadySnapshot,
  decodeResultSelectionView,
  decodeResultTreeChildPage,
  decodeResultTreeReveal,
  decodeResultTreeSelectionStatuses,
  decodeResultTreeSelectionView,
  decodeResultTreeWindow,
  decodeTriageItem,
} from './result-worker-protocol'
import type { TriageItem } from './gateway'

export class NativeResultAdapterError extends Schema.TaggedError<NativeResultAdapterError>()(
  'NativeResultAdapterError',
  {
    command: Schema.String,
    message: Schema.String,
    cause: Schema.Defect(),
  },
) {}

export interface NativeResultAdapterDependencies {
  invoke: typeof invoke
}

type NativeResultCommand =
  | 'get_scan_result_initial'
  | 'get_scan_result_page'
  | 'get_scan_result_selection_view'
  | 'get_scan_result_receipt'
  | 'get_scan_cleanup_review'
  | 'get_scan_cleanup_review_chunk'
  | 'get_scan_cleanup_review_selection_chunk'
  | 'get_scan_result_treemap'
  | 'get_scan_result_tree_window'
  | 'get_scan_result_tree_children'
  | 'get_scan_result_tree_reveal'
  | 'get_scan_result_tree_selection'
  | 'get_scan_result_tree_selection_statuses'

export const defaultNativeResultAdapterDependencies = {
  invoke,
} satisfies NativeResultAdapterDependencies

function adapterError(
  command: NativeResultCommand,
  cause: unknown,
): NativeResultAdapterError {
  return new NativeResultAdapterError({
    command,
    message: `${command} failed inside the Tauri boundary`,
    cause,
  })
}

export const getScanResultInitial = (
  scanId: string,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultReadySnapshot, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultReadySnapshot(
        await dependencies.invoke<unknown>('get_scan_result_initial', {
          scanId,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_initial', cause),
  })

export const getScanResultPage = (
  scanId: string,
  filter: ResultFilter,
  pageIndex: number,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultPage, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultPage(
        await dependencies.invoke<unknown>('get_scan_result_page', {
          scanId,
          filter,
          pageIndex,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_page', cause),
  })

export const getScanResultSelectionView = (
  scanId: string,
  selection: ResultSelection,
  paths: ReadonlyArray<string>,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultSelectionView, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultSelectionView(
        await dependencies.invoke<unknown>('get_scan_result_selection_view', {
          scanId,
          selection,
          paths,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_selection_view', cause),
  })

export const getScanResultReceipt = (
  scanId: string,
  path: string,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<TriageItem | null, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeTriageItem(
        await dependencies.invoke<unknown>('get_scan_result_receipt', {
          scanId,
          path,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_receipt', cause),
  })

export const getScanCleanupReview = (
  scanId: string,
  paths: ReadonlyArray<string>,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<CleanupReviewItem[], NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeCleanupReviewItems(
        await dependencies.invoke<unknown>('get_scan_cleanup_review', {
          scanId,
          paths,
        }),
      ),
    catch: (cause) => adapterError('get_scan_cleanup_review', cause),
  })

export const getScanCleanupReviewChunk = (
  scanId: string,
  paths: ReadonlyArray<string>,
  offset: number,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<CleanupReviewBatch, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeCleanupReviewBatch(
        await dependencies.invoke<unknown>('get_scan_cleanup_review_chunk', {
          scanId,
          paths,
          offset,
        }),
      ),
    catch: (cause) => adapterError('get_scan_cleanup_review_chunk', cause),
  })

export const getScanCleanupReviewSelectionChunk = (
  scanId: string,
  selection: ResultSelection,
  offset: number,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<CleanupReviewBatch, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeCleanupReviewBatch(
        await dependencies.invoke<unknown>(
          'get_scan_cleanup_review_selection_chunk',
          {
            scanId,
            selection,
            offset,
          },
        ),
      ),
    catch: (cause) =>
      adapterError('get_scan_cleanup_review_selection_chunk', cause),
  })

export const getScanResultTreemap = (
  scanId: string,
  path: string,
  detail: TreemapDetail,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<HierarchicalTreemapView, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeHierarchicalTreemapView(
        await dependencies.invoke<unknown>('get_scan_result_treemap', {
          scanId,
          path,
          detail,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_treemap', cause),
  })

export const getScanResultTreeWindow = (
  scanId: string,
  query: ResultTreeQuery,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultTreeWindow, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultTreeWindow(
        await dependencies.invoke<unknown>('get_scan_result_tree_window', {
          scanId,
          query,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_tree_window', cause),
  })

export const getScanResultTreeChildren = (
  scanId: string,
  query: ResultTreeChildrenQuery,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultTreeChildPage, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultTreeChildPage(
        await dependencies.invoke<unknown>('get_scan_result_tree_children', {
          scanId,
          query,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_tree_children', cause),
  })

export const getScanResultTreeReveal = (
  scanId: string,
  query: ResultTreeRevealQuery,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultTreeReveal, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultTreeReveal(
        await dependencies.invoke<unknown>('get_scan_result_tree_reveal', {
          scanId,
          path: query.path,
          filter: query.filter,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_tree_reveal', cause),
  })

export const getScanResultTreeSelection = (
  scanId: string,
  selection: ResultSelection,
  paths: ReadonlyArray<string>,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultTreeSelectionView, NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultTreeSelectionView(
        await dependencies.invoke<unknown>('get_scan_result_tree_selection', {
          scanId,
          selection,
          paths,
        }),
      ),
    catch: (cause) => adapterError('get_scan_result_tree_selection', cause),
  })

export const getScanResultTreeSelectionStatuses = (
  scanId: string,
  selection: ResultSelection,
  paths: ReadonlyArray<string>,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Effect.Effect<ResultTreeSelectionStatus[], NativeResultAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeResultTreeSelectionStatuses(
        await dependencies.invoke<unknown>(
          'get_scan_result_tree_selection_statuses',
          {
            scanId,
            selection,
            paths,
          },
        ),
      ),
    catch: (cause) =>
      adapterError('get_scan_result_tree_selection_statuses', cause),
  })
