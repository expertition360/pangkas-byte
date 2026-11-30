/** Client wrapper around native disk-backed results or the result Web Worker. */

import { Cause, Effect, Option } from 'effect'
import type {
  HierarchicalTreemapView,
  TreemapDetail,
} from './hierarchical-treemap'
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
import {
  createResultTreeCacheSession,
  type ResultTreeCacheSession,
} from './result-tree-cache'
import {
  decodeResultWorkerCommand,
  decodeResultWorkerRequestIdentity,
  decodeResultWorkerResponse,
  type ResultWorkerCommand,
  type ResultWorkerResponse,
  type ResultWorkerSource,
} from './result-worker-protocol'
import type { ScanSource, TriageItem, UserSettings } from './gateway'
import {
  defaultNativeResultAdapterDependencies,
  getScanCleanupReview,
  getScanCleanupReviewChunk,
  getScanResultInitial,
  getScanResultPage,
  getScanResultReceipt,
  getScanResultSelectionView,
  getScanResultTreemap,
  getScanResultTreeChildren,
  getScanResultTreeReveal,
  getScanResultTreeSelection,
  getScanResultTreeSelectionStatuses,
  getScanCleanupReviewSelectionChunk,
  type NativeResultAdapterDependencies,
  type NativeResultAdapterError,
} from './native-result-adapter'

export interface ResultActivity {
  phase: 'decoding' | 'classifying' | 'preparing'
  processed?: number
  total?: number
}

export interface ResultSession {
  page(filter: ResultFilter, pageIndex: number): Promise<ResultPage>
  receipt(path: string): Promise<TriageItem | null>
  /** Returns one review only when it fits the cleanup review batch cap. */
  review(paths: ReadonlyArray<string>): Promise<CleanupReviewItem[]>
  /** Read every chunk through nextOffset before submitting destructive work. */
  reviewChunk(
    paths: ReadonlyArray<string>,
    offset: number,
  ): Promise<CleanupReviewBatch>
  selectionView(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): Promise<ResultSelectionView>
  reviewSelectionChunk(
    selection: ResultSelection,
    offset: number,
  ): Promise<CleanupReviewBatch>
  treemap(path: string, detail: TreemapDetail): Promise<HierarchicalTreemapView>
  treeWindow(query: ResultTreeQuery): Promise<ResultTreeWindow>
  dispose(): void
}

export interface CreatedResultSession {
  session: ResultSession
  initial: ResultReadySnapshot
  /** Immutable per-folder tree pages with typed peek, prefetch, and cancel. */
  treeCache: ResultTreeCacheSession
}

interface PendingRequest {
  operation: Extract<ResultWorkerCommand, { type: 'request' }>['operation']
  resolve: (
    response: Extract<ResultWorkerResponse, { type: 'response' }>,
  ) => void
  reject: (error: Error) => void
}

interface PendingNativeRequest {
  reject: (error: Error) => void
}

function logWorkerBoundaryError(boundary: string, cause: unknown): void {
  Effect.runSync(
    Effect.logError(Cause.fail(cause)).pipe(
      Effect.annotateLogs({
        component: 'result-session',
        boundary,
      }),
    ),
  )
}

function runNativeResultEffect<A>(
  effect: Effect.Effect<A, NativeResultAdapterError>,
): Promise<A> {
  return Effect.runPromise(
    effect.pipe(
      Effect.tapCause((cause) =>
        Effect.logError(cause).pipe(
          Effect.annotateLogs({
            component: 'native-result-session',
            boundary: 'tauri-ipc',
          }),
        ),
      ),
    ),
  )
}

function createNativeResultSession(
  source: Extract<ScanSource, { kind: 'native' }>,
  onActivity: (activity: ResultActivity) => void,
  signal?: AbortSignal,
  dependencies: NativeResultAdapterDependencies = defaultNativeResultAdapterDependencies,
): Promise<CreatedResultSession> {
  let disposed = false
  const pending = new Set<PendingNativeRequest>()
  let removeAbortListener: (() => void) | undefined
  let activeTreeCache: ResultTreeCacheSession | undefined

  function closedError(): Error {
    return new Error('Result session was closed.')
  }

  function close(error: Error): void {
    if (disposed) return
    disposed = true
    removeAbortListener?.()
    removeAbortListener = undefined
    activeTreeCache?.dispose()
    activeTreeCache = undefined
    for (const request of pending) request.reject(error)
    pending.clear()
  }

  function request<A>(
    effect: Effect.Effect<A, NativeResultAdapterError>,
  ): Promise<A> {
    if (disposed) return Promise.reject(closedError())
    return new Promise((resolve, reject) => {
      const pendingRequest: PendingNativeRequest = { reject }
      pending.add(pendingRequest)
      void runNativeResultEffect(effect).then(
        (value) => {
          pending.delete(pendingRequest)
          if (!disposed) resolve(value)
        },
        (cause: unknown) => {
          pending.delete(pendingRequest)
          if (!disposed) {
            reject(
              cause instanceof Error
                ? cause
                : new Error('Native result request failed.'),
            )
          }
        },
      )
    })
  }

  const onAbort = (): void => {
    close(new Error('Result preparation was cancelled.'))
  }

  if (signal?.aborted === true) {
    return Promise.reject(new Error('Result preparation was cancelled.'))
  }
  if (signal !== undefined) {
    signal.addEventListener('abort', onAbort, { once: true })
    removeAbortListener = () => signal.removeEventListener('abort', onAbort)
    if (signal.aborted) onAbort()
  }

  const ready = (async (): Promise<CreatedResultSession> => {
    onActivity({ phase: 'preparing' })
    const initial = await request(
      getScanResultInitial(source.handle.scanId, dependencies),
    )
    if (disposed) throw closedError()

    const scanId = source.handle.scanId
    const treeCache = createResultTreeCacheSession({
      rootPath: initial.treemap.rootPath,
      childrenPage: (query) =>
        request(getScanResultTreeChildren(scanId, query, dependencies)),
      reveal: (query) =>
        request(getScanResultTreeReveal(scanId, query, dependencies)),
      selection: (selection, paths) =>
        request(
          getScanResultTreeSelection(scanId, selection, paths, dependencies),
        ),
      selectionStatuses: (selection, paths) =>
        request(
          getScanResultTreeSelectionStatuses(
            scanId,
            selection,
            paths,
            dependencies,
          ),
        ),
    })
    activeTreeCache = treeCache
    const session: ResultSession = {
      page: (filter, pageIndex) =>
        request(getScanResultPage(scanId, filter, pageIndex, dependencies)),
      receipt: (path) =>
        request(getScanResultReceipt(scanId, path, dependencies)),
      review: (paths) =>
        request(getScanCleanupReview(scanId, paths, dependencies)),
      reviewChunk: (paths, offset) =>
        request(getScanCleanupReviewChunk(scanId, paths, offset, dependencies)),
      selectionView: (selection, paths) =>
        request(
          getScanResultSelectionView(scanId, selection, paths, dependencies),
        ),
      reviewSelectionChunk: (selection, offset) =>
        request(
          getScanCleanupReviewSelectionChunk(
            scanId,
            selection,
            offset,
            dependencies,
          ),
        ),
      treemap: (path, detail) =>
        request(getScanResultTreemap(scanId, path, detail, dependencies)),
      treeWindow: (query) => treeCache.treeWindow(query),
      dispose: () => close(closedError()),
    }
    return { session, initial, treeCache }
  })()

  return ready.catch((cause: unknown) => {
    close(
      cause instanceof Error ? cause : new Error('Result preparation failed.'),
    )
    throw cause
  })
}

export function createResultSession(
  source: ScanSource,
  settings: UserSettings,
  onActivity: (activity: ResultActivity) => void,
  signal?: AbortSignal,
  nativeDependencies?: NativeResultAdapterDependencies,
): Promise<CreatedResultSession> {
  if (source.kind === 'native') {
    return createNativeResultSession(
      source,
      onActivity,
      signal,
      nativeDependencies,
    )
  }

  let worker: Worker
  try {
    worker = new Worker(new URL('./result-worker.ts', import.meta.url), {
      type: 'module',
    })
  } catch (error) {
    logWorkerBoundaryError('web-worker-startup', error)
    return Promise.reject(
      error instanceof Error
        ? error
        : new Error('Result worker failed to start.'),
    )
  }
  const pending = new Map<number, PendingRequest>()
  let nextRequestId = 1
  let disposed = false
  let initialized = false
  let activeTreeCache: ResultTreeCacheSession | undefined

  const ready = new Promise<CreatedResultSession>((resolve, reject) => {
    function onAbort(): void {
      fail(new Error('Result preparation was cancelled.'))
    }

    function fail(error: Error): void {
      if (disposed) return
      disposed = true
      signal?.removeEventListener('abort', onAbort)
      activeTreeCache?.dispose()
      activeTreeCache = undefined
      worker.terminate()
      for (const item of pending.values()) item.reject(error)
      pending.clear()
      reject(error)
    }

    function request(
      command: Extract<ResultWorkerCommand, { type: 'request' }>,
    ): Promise<Extract<ResultWorkerResponse, { type: 'response' }>> {
      if (disposed) {
        return Promise.reject(new Error('Result session was closed.'))
      }
      try {
        decodeResultWorkerCommand(command)
      } catch (error) {
        return Promise.reject(
          error instanceof Error
            ? error
            : new Error('Result worker request was invalid.'),
        )
      }
      return new Promise((requestResolve, requestReject) => {
        pending.set(command.requestId, {
          operation: command.operation,
          resolve: requestResolve,
          reject: requestReject,
        })
        try {
          worker.postMessage(command)
        } catch (error) {
          pending.delete(command.requestId)
          requestReject(
            error instanceof Error
              ? error
              : new Error('Result worker request could not be sent.'),
          )
        }
      })
    }

    async function treeChildrenRequest(
      query: ResultTreeChildrenQuery,
    ): Promise<ResultTreeChildPage> {
      const requestId = nextRequestId++
      const response = await request({
        type: 'request',
        requestId,
        operation: 'treeChildren',
        query,
      })
      if (
        response.type === 'response' &&
        response.operation === 'treeChildren'
      ) {
        return response.value
      }
      throw new Error(
        'Result worker returned an invalid tree children response.',
      )
    }

    async function treeRevealRequest(
      query: ResultTreeRevealQuery,
    ): Promise<ResultTreeReveal> {
      const requestId = nextRequestId++
      const response = await request({
        type: 'request',
        requestId,
        operation: 'treeReveal',
        query,
      })
      if (response.type === 'response' && response.operation === 'treeReveal') {
        return response.value
      }
      throw new Error('Result worker returned an invalid tree reveal response.')
    }

    async function treeSelectionRequest(
      selection: ResultSelection,
      paths: ReadonlyArray<string>,
    ): Promise<ResultTreeSelectionView> {
      const requestId = nextRequestId++
      const response = await request({
        type: 'request',
        requestId,
        operation: 'treeSelection',
        selection,
        paths,
      })
      if (
        response.type === 'response' &&
        response.operation === 'treeSelection'
      ) {
        return response.value
      }
      throw new Error(
        'Result worker returned an invalid tree selection response.',
      )
    }

    async function treeSelectionStatusesRequest(
      selection: ResultSelection,
      paths: ReadonlyArray<string>,
    ): Promise<ResultTreeSelectionStatus[]> {
      const requestId = nextRequestId++
      const response = await request({
        type: 'request',
        requestId,
        operation: 'treeSelectionStatuses',
        selection,
        paths,
      })
      if (
        response.type === 'response' &&
        response.operation === 'treeSelectionStatuses'
      ) {
        return response.value
      }
      throw new Error(
        'Result worker returned an invalid tree selection status response.',
      )
    }

    const session: ResultSession = {
      async page(filter, pageIndex) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'page',
          filter,
          pageIndex,
        })
        if (response.type === 'response' && response.operation === 'page') {
          return response.value
        }
        throw new Error('Result worker returned an invalid page response.')
      },
      async receipt(path) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'receipt',
          path,
        })
        if (response.type === 'response' && response.operation === 'receipt') {
          return response.value
        }
        throw new Error('Result worker returned an invalid receipt response.')
      },
      async review(paths) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'review',
          paths,
        })
        if (response.type === 'response' && response.operation === 'review') {
          return response.value
        }
        throw new Error('Result worker returned an invalid review response.')
      },
      async reviewChunk(paths, offset) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'reviewChunk',
          paths,
          offset,
        })
        if (
          response.type === 'response' &&
          response.operation === 'reviewChunk'
        ) {
          return response.value
        }
        throw new Error(
          'Result worker returned an invalid cleanup review batch.',
        )
      },
      async selectionView(selection, paths) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'selectionView',
          selection,
          paths,
        })
        if (
          response.type === 'response' &&
          response.operation === 'selectionView'
        ) {
          return response.value
        }
        throw new Error(
          'Result worker returned an invalid selection view response.',
        )
      },
      async reviewSelectionChunk(selection, offset) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'reviewSelectionChunk',
          selection,
          offset,
        })
        if (
          response.type === 'response' &&
          response.operation === 'reviewSelectionChunk'
        ) {
          return response.value
        }
        throw new Error(
          'Result worker returned an invalid selection review batch.',
        )
      },
      async treemap(path, detail) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'treemap',
          path,
          detail,
        })
        if (response.type === 'response' && response.operation === 'treemap') {
          return response.value
        }
        throw new Error('Result worker returned an invalid treemap response.')
      },
      async treeWindow(query) {
        const requestId = nextRequestId++
        const response = await request({
          type: 'request',
          requestId,
          operation: 'treeWindow',
          query,
        })
        if (
          response.type === 'response' &&
          response.operation === 'treeWindow'
        ) {
          return response.value
        }
        throw new Error(
          'Result worker returned an invalid tree window response.',
        )
      },
      dispose() {
        if (disposed) return
        disposed = true
        activeTreeCache?.dispose()
        activeTreeCache = undefined
        worker.terminate()
        for (const item of pending.values()) {
          item.reject(new Error('Result session was closed.'))
        }
        pending.clear()
      },
    }

    worker.onmessage = (event: MessageEvent<unknown>) => {
      const identity = Option.getOrUndefined(
        decodeResultWorkerRequestIdentity(event.data),
      )
      let message: ResultWorkerResponse
      try {
        message = decodeResultWorkerResponse(event.data)
      } catch (error) {
        logWorkerBoundaryError('web-worker-protocol', error)
        const protocolError =
          error instanceof Error
            ? error
            : new Error('Result worker returned an invalid message.')
        if (identity === undefined) {
          fail(protocolError)
          return
        }
        const item = pending.get(identity.requestId)
        pending.delete(identity.requestId)
        if (item === undefined) fail(protocolError)
        else item.reject(protocolError)
        return
      }
      if (message.type === 'activity') {
        onActivity(message)
        return
      }
      if (message.type === 'ready') {
        if (initialized) {
          fail(new Error('Result worker initialized more than once.'))
          return
        }
        initialized = true
        const treeCache = createResultTreeCacheSession({
          rootPath: message.value.treemap.rootPath,
          childrenPage: treeChildrenRequest,
          reveal: treeRevealRequest,
          selection: treeSelectionRequest,
          selectionStatuses: treeSelectionStatusesRequest,
        })
        activeTreeCache = treeCache
        session.treeWindow = (query) => treeCache.treeWindow(query)
        signal?.removeEventListener('abort', onAbort)
        resolve({ session, initial: message.value, treeCache })
        return
      }
      if (message.type === 'failure') {
        if (message.requestId === undefined) {
          fail(new Error(message.message))
          return
        }
        const item = pending.get(message.requestId)
        pending.delete(message.requestId)
        if (item === undefined) {
          fail(new Error('Result worker returned an uncorrelated failure.'))
        } else {
          item.reject(new Error(message.message))
        }
        return
      }
      const item = pending.get(message.requestId)
      pending.delete(message.requestId)
      if (item === undefined) {
        fail(new Error('Result worker returned an uncorrelated response.'))
      } else if (item.operation !== message.operation) {
        item.reject(
          new Error(
            `Result worker returned ${message.operation} for a ${item.operation} request.`,
          ),
        )
      } else {
        item.resolve(message)
      }
    }

    worker.onerror = (event) => {
      const error = new Error(event.message || 'Result worker failed.')
      logWorkerBoundaryError('web-worker-error', error)
      fail(error)
    }
    worker.onmessageerror = () => {
      const error = new Error('Result worker returned an unreadable message.')
      logWorkerBoundaryError('web-worker-messageerror', error)
      fail(error)
    }

    const workerSource: ResultWorkerSource =
      source.kind === 'encoded'
        ? { kind: 'encoded', bytes: source.bytes }
        : { kind: 'decoded', result: source.result }
    const initialize: ResultWorkerCommand = {
      type: 'initialize',
      source: workerSource,
      info: source.systemInfo,
      settings,
    }
    if (signal?.aborted === true) {
      onAbort()
      return
    }
    signal?.addEventListener('abort', onAbort, { once: true })
    try {
      decodeResultWorkerCommand(initialize)
      if (workerSource.kind === 'encoded') {
        worker.postMessage(initialize, [workerSource.bytes])
      } else {
        worker.postMessage(initialize)
      }
    } catch (error) {
      fail(
        error instanceof Error
          ? error
          : new Error('Result worker initialization failed.'),
      )
    }
  })

  return ready
}
