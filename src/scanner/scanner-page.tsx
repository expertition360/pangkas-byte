import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Effect } from 'effect'
import {
  focusVisibleDestination,
  isFocusableRestoreTarget,
  useAppBlockingActivity,
} from '../app-blocking-loader'
import {
  hasSandboxGrant,
  pickFolder,
  registerSandboxGrant,
} from '../domain/dialog-adapter'
import {
  DEFAULT_SETTINGS,
  isPermanentDeleteCancelledMessage,
  resolveGateway,
  type ScanGateway,
  type SystemInfo,
  type TriageItem,
  type UserSettings,
} from '../domain/gateway'
import type {
  HierarchicalTreemapView,
  TreemapDetail,
} from '../domain/hierarchical-treemap'
import {
  CLEANUP_REVIEW_BATCH_SIZE,
  deselectResultPath,
  emptyResultSelection,
  includeMatchingFilter,
  includeResultPath,
  removeMatchingFilter,
  resultPathIsProperDescendant,
  resultSelectionStatusPaths,
  type CleanupReviewBatch,
  type CleanupReviewItem,
  type ResultPage,
  type ResultRow,
  type ResultSelection,
  type ResultSelectionView,
  type ResultSummary,
  type ResultTreeRow,
  type ResultTreeSelectionStatus,
  type ResultTreeWindow,
} from '../domain/result-model'
import {
  createResultSession,
  type ResultSession,
} from '../domain/result-session'
import type { ResultTreeCacheSession } from '../domain/result-tree-cache'
import { RESULTS_PAGE_SIZE } from '../domain/results-window'
import { getSettings, saveSettings } from '../domain/settings-adapter'
import { cleanupFailureReceipt, type CleanupReceipt } from './cleanup-receipt'
import {
  EXPLORER_PREWARM_KEY_LIMIT,
  detectExplorerPrewarmBudget,
  explorerChildrenPrewarmKey,
  explorerExpansionPrewarmQuery,
  explorerInitialPrewarmPlan,
  explorerPrewarmKey,
} from './explorer-prewarm'
import {
  emptyResultSelectionView as emptySelectionView,
  legacySelectionViewFromTree,
  loadExplorerTreeSelectionView,
} from './explorer-selection'
import {
  defaultExplorerViewForFilter,
  explorerListCacheIdentity,
  explorerListPageCacheKey,
  explorerTreeCacheIdentity,
  explorerTreePageCacheKey,
  type ExplorerViewMode,
} from './explorer-tree'
import { formatBytes } from './format-bytes'
import { PickScreen, ScanErrorScreen } from './pick-screen'
import { resolveRefreshedScanSource } from './refresh-source'
import { ReportScreen } from './report-screen'
import { ResultsScreen } from './results-screen'
import { ReviewScreen } from './review-screen'
import type {
  Filter,
  Phase,
  RefreshMode,
  RefreshState,
  ResultMetadata,
  ReviewSummary,
} from './scanner-shared'
import { ScanningScreen, type ScanActivity } from './scanning-screen'
import {
  RESULT_PAGE_CACHE_LIMIT,
  REVIEW_CHUNK_CACHE_LIMIT,
  setBoundedWindowValue,
} from './virtual-window'

// ---- module-level state cache ----
// Preserves completed results across an unexpected component remount. The root
// layout keeps this component mounted during normal route navigation. Nothing
// persists between app launches.
interface ScanSession {
  phase: Phase
  session: ResultSession
  treeCache: ResultTreeCacheSession
  summary: ResultSummary
  treeWindow: ResultTreeWindow
  treeExpandedPaths: string[]
  treePageIndex: number
  selectionVersion: number
  treemap: HierarchicalTreemapView
  gaps: Array<{ path: string; status: string }>
  gapTotal: number
  metadata: ResultMetadata
  filter: Filter
  explorerView: ExplorerViewMode
  selection: ResultSelection
  target: string
  scanKind: 'home' | 'volume' | 'folder'
}

let cachedSession: ScanSession | null = null

function saveSession(session: ScanSession): void {
  if (cachedSession !== null && cachedSession.session !== session.session) {
    cachedSession.session.dispose()
  }
  cachedSession = session
}

function loadSession(): ScanSession | null {
  return cachedSession
}

function clearSession(): void {
  cachedSession?.session.dispose()
  cachedSession = null
}

function invalidateCachedAuthority(): void {
  if (cachedSession === null) return
  cachedSession = {
    ...cachedSession,
    metadata: { ...cachedSession.metadata, scanId: null },
  }
}

function volumeRoot(info: SystemInfo | null): string {
  if (info?.platform !== 'win32') return '/'
  return info.homePath.match(/^[a-z]:/i)?.[0].concat('\\') ?? info.homePath
}

function activeTargetPath(
  selected: 'home' | 'volume' | 'folder',
  customTarget: string,
  info: SystemInfo | null,
): string {
  if (selected === 'folder') return customTarget
  if (selected === 'volume') return customTarget
  return info?.homePath ?? customTarget
}

export function ScannerPage() {
  const [phase, setPhase] = useState<Phase>('pick')
  const [initializationPending, setInitializationPending] = useState(true)
  const [gateway, setGateway] = useState<ScanGateway | null>(null)
  const [info, setInfo] = useState<SystemInfo | null>(null)
  const [settings, setSettings] = useState<UserSettings>(DEFAULT_SETTINGS)
  const [target, setTarget] = useState('/Users/demo')
  const [selectedTarget, setSelectedTarget] = useState<
    'home' | 'volume' | 'folder'
  >('home')
  const [targetPickerPending, setTargetPickerPending] = useState<
    'volume' | 'folder' | null
  >(null)
  const [progress, setProgress] = useState<ScanActivity>({
    entriesSeen: 0,
    bytesSeen: 0,
    currentDir: '',
    phase: 'walking',
  })
  const [gaps, setGaps] = useState<Array<{ path: string; status: string }>>([])
  const [gapTotal, setGapTotal] = useState(0)
  const [resultMetadata, setResultMetadata] = useState<ResultMetadata | null>(
    null,
  )
  const [resultSession, setResultSession] = useState<ResultSession | null>(null)
  const [treeCache, setTreeCache] = useState<ResultTreeCacheSession | null>(
    null,
  )
  const [resultSummary, setResultSummary] = useState<ResultSummary | null>(null)
  const [treeWindow, setTreeWindow] = useState<ResultTreeWindow | null>(null)
  const [treeExpandedPaths, setTreeExpandedPaths] = useState<string[]>([])
  const [treePageIndex, setTreePageIndex] = useState(0)
  const [treePending, setTreePending] = useState(false)
  const [treeError, setTreeError] = useState<string | null>(null)
  const [treeRevealPath, setTreeRevealPath] = useState<string | null>(null)
  const [treeRevealFocus, setTreeRevealFocus] = useState(false)
  const [treeCacheVersion, bumpTreeCacheVersion] = useState(0)
  const [explorerView, setExplorerView] = useState<ExplorerViewMode>('tree')
  const [listPage, setListPage] = useState<ResultPage | null>(null)
  const [listPageIndex, setListPageIndex] = useState(0)
  const [listPending, setListPending] = useState(false)
  const [listError, setListError] = useState<string | null>(null)
  const [listCacheVersion, bumpListCacheVersion] = useState(0)
  const [treemap, setTreemap] = useState<HierarchicalTreemapView | null>(null)
  const [treemapDetail, setTreemapDetail] = useState<TreemapDetail>('medium')
  const [selection, setSelection] =
    useState<ResultSelection>(emptyResultSelection)
  const [selectionVersion, setSelectionVersion] = useState(0)
  const [selectionView, setSelectionView] =
    useState<ResultSelectionView>(emptySelectionView)
  const [treeSelectionStatuses, setTreeSelectionStatuses] = useState<
    ReadonlyArray<ResultTreeSelectionStatus>
  >([])
  const [selectionPending, setSelectionPending] = useState(false)
  const [reviewItems, setReviewItems] = useState<CleanupReviewItem[]>([])
  const [reviewSummary, setReviewSummary] = useState<ReviewSummary | null>(null)
  const [reviewSelection, setReviewSelection] =
    useState<ResultSelection | null>(null)
  const [reviewOffset, setReviewOffset] = useState(0)
  const [reviewLoadError, setReviewLoadError] = useState<string | null>(null)
  const [reviewLoadErrorOffset, setReviewLoadErrorOffset] = useState<
    number | null
  >(null)
  const [receipt, setReceipt] = useState<TriageItem | null>(null)
  const [filter, setFilter] = useState<Filter>('all')
  const [permanentConfirmed, setPermanentConfirmed] = useState(false)
  const [report, setReport] = useState<CleanupReceipt | null>(null)
  const [scanError, setScanError] = useState<string | null>(null)
  const [settingsError, setSettingsError] = useState<string | null>(null)
  const [settingsStatus, setSettingsStatus] = useState<
    'idle' | 'saving' | 'saved'
  >('idle')
  const [selectionNotice, setSelectionNotice] = useState<string | null>(null)
  const [refreshState, setRefreshState] = useState<RefreshState>('idle')
  const [refreshMode, setRefreshMode] = useState<RefreshMode>('full')
  const [refreshError, setRefreshError] = useState<string | null>(null)
  const [cancelRequested, setCancelRequested] = useState(false)
  const [treemapPending, setTreemapPending] = useState(false)
  const [receiptPending, setReceiptPending] = useState(false)
  const [reviewPending, setReviewPending] = useState(false)
  const [batchPending, setBatchPending] = useState(false)
  const [batchOperation, setBatchOperation] = useState<
    'cleanup' | 'retry' | 'restore' | null
  >(null)
  const [batchError, setBatchError] = useState<string | null>(null)

  const scanStartedRef = useRef(false)
  const gatewayRef = useRef<ScanGateway | null>(null)
  const scanAbortRef = useRef<AbortController | null>(null)
  const treemapRequestRef = useRef(0)
  const treemapTargetRef = useRef<string | null>(null)
  const treeRequestRef = useRef(0)
  const treeInFlightKeysRef = useRef<Set<string>>(new Set())
  const treePendingKeysRef = useRef<Set<string>>(new Set())
  const treeIdentityRef = useRef('')
  const treeRevealPathRef = useRef<string | null>(null)
  const treePageIndexRef = useRef(0)
  const skipTreeLoadRef = useRef(false)
  const listRequestRef = useRef(0)
  const listInFlightKeysRef = useRef<Set<string>>(new Set())
  const listPendingKeysRef = useRef<Set<string>>(new Set())
  const listIdentityRef = useRef('')
  const listPageIndexRef = useRef(0)
  const listPageCacheRef = useRef<Map<string, ResultPage>>(new Map())
  const selectionRequestRef = useRef(0)
  const receiptRequestRef = useRef(0)
  const reviewRequestRef = useRef(0)
  const refreshRequestRef = useRef(0)
  const settingsRequestRef = useRef(0)
  const receiptReturnFocusRef = useRef<HTMLElement | null>(null)
  const batchPendingRef = useRef(false)
  const selectionPendingRef = useRef(false)
  const reviewPendingRef = useRef(false)
  const resultSessionRef = useRef<ResultSession | null>(null)
  const treeCacheRef = useRef<ResultTreeCacheSession | null>(null)
  const treeWindowRef = useRef<ResultTreeWindow | null>(null)
  const selectionRef = useRef<ResultSelection>(emptyResultSelection())
  const prewarmedKeysRef = useRef<Set<string>>(new Set())
  const prewarmedChildrenKeysRef = useRef<Set<string>>(new Set())
  const prewarmTimerRef = useRef<number | null>(null)
  const treeWindowCacheRef = useRef<Map<string, ResultTreeWindow>>(new Map())
  const reviewChunkCacheRef = useRef<Map<string, CleanupReviewBatch>>(new Map())
  const reviewTokenRef = useRef<string | null>(null)
  const componentDisposedRef = useRef(false)

  const resetTreeRequestState = useCallback(() => {
    treeInFlightKeysRef.current.clear()
    treePendingKeysRef.current.clear()
    setTreePending(false)
  }, [])

  const resetListRequestState = useCallback(() => {
    listInFlightKeysRef.current.clear()
    listPendingKeysRef.current.clear()
    setListPending(false)
  }, [])

  // Restore cached session on mount (survives navigation to the guide).
  useEffect(() => {
    const session = loadSession()
    if (
      session !== null &&
      session.phase !== 'pick' &&
      session.phase !== 'scanning'
    ) {
      setPhase(session.phase)
      setResultSession(session.session)
      setTreeCache(session.treeCache)
      setResultSummary(session.summary)
      setTreeWindow(session.treeWindow)
      setTreeExpandedPaths(session.treeExpandedPaths)
      setTreePageIndex(session.treePageIndex)
      setSelectionVersion(session.selectionVersion)
      setTreemap(session.treemap)
      setTreemapDetail(session.treemap.detail)
      setGaps(session.gaps)
      setGapTotal(session.gapTotal)
      setResultMetadata(session.metadata)
      setFilter(session.filter)
      setExplorerView(session.explorerView)
      setListPage(null)
      setListPageIndex(0)
      setListError(null)
      listPageCacheRef.current.clear()
      bumpListCacheVersion((version) => version + 1)
      setSelection(session.selection ?? emptyResultSelection())
      setTarget(session.target)
      setSelectedTarget(session.scanKind)
      treeWindowCacheRef.current.clear()
      treeWindowCacheRef.current = setBoundedWindowValue(
        treeWindowCacheRef.current,
        explorerTreePageCacheKey(
          explorerTreeCacheIdentity(
            session.metadata.scanId ?? 'session',
            session.filter,
            session.treeExpandedPaths,
            session.selectionVersion,
          ),
          session.treePageIndex,
        ),
        session.treeWindow,
        RESULT_PAGE_CACHE_LIMIT,
      )
      bumpTreeCacheVersion((version) => version + 1)
    }
  }, [])

  useEffect(() => {
    gatewayRef.current = gateway
  }, [gateway])

  useEffect(() => {
    resultSessionRef.current = resultSession
  }, [resultSession])

  useEffect(
    () => () => {
      componentDisposedRef.current = true
      treeRequestRef.current += 1
      resetTreeRequestState()
      listRequestRef.current += 1
      resetListRequestState()
      treemapRequestRef.current += 1
      selectionRequestRef.current += 1
      receiptRequestRef.current += 1
      reviewRequestRef.current += 1
      refreshRequestRef.current += 1
      selectionPendingRef.current = false
      reviewPendingRef.current = false
    },
    [resetListRequestState, resetTreeRequestState],
  )

  useEffect(
    () => () => {
      scanAbortRef.current?.abort()
      if (scanStartedRef.current) void gatewayRef.current?.cancel()
    },
    [],
  )

  // Save session whenever it changes meaningfully.
  useEffect(() => {
    if (
      phase === 'results' &&
      resultSession !== null &&
      treeCache !== null &&
      resultSummary !== null &&
      treeWindow !== null &&
      resultMetadata !== null &&
      treemap !== null
    ) {
      saveSession({
        phase,
        session: resultSession,
        treeCache,
        summary: resultSummary,
        treeWindow,
        treeExpandedPaths,
        treePageIndex,
        selectionVersion,
        treemap,
        gaps,
        gapTotal,
        metadata: resultMetadata,
        filter,
        explorerView,
        selection,
        target,
        scanKind: selectedTarget,
      })
    }
  }, [
    phase,
    resultSession,
    treeCache,
    resultSummary,
    treeWindow,
    treeExpandedPaths,
    treePageIndex,
    selectionVersion,
    treemap,
    gaps,
    gapTotal,
    resultMetadata,
    filter,
    explorerView,
    selection,
    target,
    selectedTarget,
  ])

  useEffect(() => {
    let disposed = false
    void (async () => {
      try {
        const gw = await resolveGateway()
        if (disposed) return
        setGateway(gw)
        const loadedInfo = await gw.systemInfo()
        if (disposed) return
        setInfo(loadedInfo)
        setTarget((current) =>
          current === '/Users/demo' ? loadedInfo.homePath : current,
        )
        if (gw.kind === 'desktop') {
          try {
            const loaded = await Effect.runPromise(
              getSettings().pipe(
                Effect.tapCause((cause) =>
                  Effect.logError(cause).pipe(
                    Effect.annotateLogs({
                      component: 'scanner-settings',
                      boundary: 'tauri-get-settings',
                    }),
                  ),
                ),
              ),
            )
            if (!disposed) setSettings(loaded)
          } catch {
            if (!disposed) {
              setSettingsError(
                'Saved settings could not be loaded. The defaults remain active.',
              )
            }
          }
        }
      } catch (error) {
        if (disposed) return
        const message =
          error instanceof Error ? error.message : 'The desktop shell failed.'
        setScanError(`The desktop shell could not start. ${message}`)
        setPhase('error')
      } finally {
        if (!disposed) setInitializationPending(false)
      }
    })()
    return () => {
      disposed = true
    }
  }, [])

  const persistSettings = useCallback(
    (next: UserSettings) => {
      const requestId = ++settingsRequestRef.current
      setSettings(next)
      setSettingsError(null)
      if (gateway?.kind !== 'desktop') {
        setSettingsStatus('saved')
        return
      }
      setSettingsStatus('saving')
      void Effect.runPromise(
        saveSettings(next).pipe(
          Effect.tapCause((cause) =>
            Effect.logError(cause).pipe(
              Effect.annotateLogs({
                component: 'scanner-settings',
                boundary: 'tauri-save-settings',
              }),
            ),
          ),
        ),
      )
        .then((saved) => {
          if (requestId !== settingsRequestRef.current) return
          setSettings(saved)
          setSettingsStatus('saved')
        })
        .catch(() => {
          if (requestId !== settingsRequestRef.current) return
          setSettingsStatus('idle')
          setSettingsError(
            'Settings could not be saved. They still apply to this scan, but will not survive relaunch.',
          )
        })
    },
    [gateway],
  )

  const applyPreset = useCallback(
    (preset: UserSettings) => persistSettings(preset),
    [persistSettings],
  )

  const updateAdvanced = useCallback(
    (patch: Partial<UserSettings>) =>
      persistSettings({ ...settings, ...patch }),
    [persistSettings, settings],
  )

  const persistSandboxGrant = useCallback(
    async (chosenPath: string) => {
      if (gateway?.kind !== 'desktop' || info?.sandboxed !== true) return
      const updatedRoots = await Effect.runPromise(
        registerSandboxGrant(chosenPath).pipe(
          Effect.tapCause((cause) =>
            Effect.logError(cause).pipe(
              Effect.annotateLogs({
                component: 'scanner-sandbox-grant',
                boundary: 'tauri-register-sandbox-grant',
              }),
            ),
          ),
        ),
      ).catch(() => null)
      if (updatedRoots !== null) {
        setInfo((current) =>
          current === null
            ? current
            : { ...current, grantedRoots: updatedRoots },
        )
      }
    },
    [gateway?.kind, info?.sandboxed],
  )

  const runScanForTarget = useCallback(
    (targetPath: string, retainAllFiles: boolean) => {
      if (gateway === null || scanStartedRef.current) return
      reviewRequestRef.current += 1
      receiptRequestRef.current += 1
      refreshRequestRef.current += 1
      treeRequestRef.current += 1
      resetTreeRequestState()
      treemapRequestRef.current += 1
      selectionRequestRef.current += 1
      if (cachedSession !== null) clearSession()
      else resultSession?.dispose()
      resultSessionRef.current = null
      setResultSession(null)
      setTreeCache(null)
      setResultSummary(null)
      setTreeWindow(null)
      setTreeExpandedPaths([])
      setTreePageIndex(0)
      setTreePending(false)
      setTreeError(null)
      setTreeRevealPath(null)
      setTreeRevealFocus(false)
      setResultMetadata(null)
      setTreemap(null)
      setReviewItems([])
      setReviewSummary(null)
      setReviewSelection(null)
      setReviewOffset(0)
      setReviewPending(false)
      reviewPendingRef.current = false
      setReviewLoadError(null)
      setReviewLoadErrorOffset(null)
      setBatchOperation(null)
      setBatchPending(false)
      batchPendingRef.current = false
      setBatchError(null)
      treeWindowCacheRef.current.clear()
      listRequestRef.current += 1
      resetListRequestState()
      listPageCacheRef.current.clear()
      setListPage(null)
      setListPageIndex(0)
      setListError(null)
      setExplorerView('tree')
      bumpListCacheVersion((version) => version + 1)
      reviewChunkCacheRef.current.clear()
      reviewTokenRef.current = null
      bumpTreeCacheVersion((version) => version + 1)
      setReceipt(null)
      setReceiptPending(false)
      setReport(null)
      setSelection(emptyResultSelection())
      setSelectionVersion(0)
      setSelectionView(emptySelectionView())
      setTreeSelectionStatuses([])
      setSelectionPending(false)
      selectionPendingRef.current = false
      setSelectionNotice(null)
      setRefreshState('idle')
      setRefreshMode('full')
      setRefreshError(null)
      scanStartedRef.current = true
      scanAbortRef.current?.abort()
      const scanController = new AbortController()
      scanAbortRef.current = scanController
      setScanError(null)
      setCancelRequested(false)

      setProgress({
        entriesSeen: 0,
        bytesSeen: 0,
        currentDir: targetPath,
        phase: 'walking',
      })
      setPhase('scanning')

      gateway
        .scan(
          {
            target: targetPath,
            staleDays: settings.staleDays,
            largeMb: settings.largeMb,
            retainAllFiles,
          },
          (snapshot) => {
            if (
              !scanController.signal.aborted &&
              !componentDisposedRef.current
            ) {
              setProgress(snapshot)
            }
          },
        )
        .then((source) =>
          createResultSession(
            source,
            settings,
            (activity) => {
              if (
                scanController.signal.aborted ||
                componentDisposedRef.current
              ) {
                return
              }
              setProgress((current) => ({
                ...current,
                phase: activity.phase,
                processedItems: activity.processed,
                totalItems: activity.total,
              }))
            },
            scanController.signal,
          ),
        )
        .then((created) => {
          if (scanController.signal.aborted || componentDisposedRef.current) {
            created.session.dispose()
            return
          }
          setResultSession(created.session)
          setTreeCache(created.treeCache)
          setResultSummary(created.initial.summary)
          setTreemap(created.initial.treemap)
          setTreemapDetail(created.initial.treemap.detail)
          setGaps(
            created.initial.gaps.map((gap) => ({
              path: gap.path,
              status: gap.status,
            })),
          )
          setGapTotal(created.initial.gapTotal)
          setResultMetadata({
            scanId: created.initial.scanId,
            unknownGapTotal: created.initial.unknownGapTotal,
            policySkips: created.initial.policySkips,
            cancelled: created.initial.cancelled,
            incomplete: created.initial.incomplete,
          })
          setFilter('all')
          setExplorerView('tree')
          setListPage(created.initial.page)
          setListPageIndex(0)
          setListError(null)
          listPageCacheRef.current = setBoundedWindowValue(
            new Map(),
            explorerListPageCacheKey(
              explorerListCacheIdentity(
                created.initial.scanId ?? 'session',
                'all',
              ),
              0,
            ),
            created.initial.page,
            RESULT_PAGE_CACHE_LIMIT,
          )
          bumpListCacheVersion((version) => version + 1)
          setSelection(emptyResultSelection())
          setSelectionView(emptySelectionView())
          setTreeSelectionStatuses([])
          setSelectionPending(false)
          selectionPendingRef.current = false
          scanStartedRef.current = false
          if (scanAbortRef.current === scanController)
            scanAbortRef.current = null
          setCancelRequested(false)
          setPhase('results')
        })
        .catch((error: Error) => {
          if (scanController.signal.aborted || componentDisposedRef.current)
            return
          scanStartedRef.current = false
          if (scanAbortRef.current === scanController)
            scanAbortRef.current = null
          setCancelRequested(false)
          setScanError(
            `The scan failed. Your files were not changed. ${error.message}`,
          )
          setPhase('error')
        })
    },
    [
      gateway,
      resetListRequestState,
      resetTreeRequestState,
      resultSession,
      settings,
    ],
  )

  const startScan = useCallback(() => {
    if (gateway === null || scanStartedRef.current) return
    const targetPath = activeTargetPath(selectedTarget, target, info)
    if (
      gateway.kind === 'desktop' &&
      info?.sandboxed === true &&
      !hasSandboxGrant(targetPath, info.grantedRoots ?? [])
    ) {
      if (targetPickerPending !== null) return
      setTargetPickerPending(selectedTarget === 'volume' ? 'volume' : 'folder')
      void (async () => {
        try {
          const chosen = await Effect.runPromise(
            pickFolder(targetPath).pipe(
              Effect.tapCause((cause) =>
                Effect.logError(cause).pipe(
                  Effect.annotateLogs({
                    component: 'scanner-sandbox-grant',
                    boundary: 'tauri-directory-dialog',
                  }),
                ),
              ),
            ),
          ).catch(() => null)
          if (chosen === null || componentDisposedRef.current) return
          await persistSandboxGrant(chosen)
          if (componentDisposedRef.current) return
          setTarget(chosen)
          const sameAsHome =
            selectedTarget === 'home' &&
            chosen.replace(/\/+$/, '').toLowerCase() ===
              info.homePath.replace(/\/+$/, '').toLowerCase()
          const nextSelected =
            selectedTarget === 'home' && !sameAsHome ? 'folder' : selectedTarget
          if (nextSelected !== selectedTarget) {
            setSelectedTarget(nextSelected)
          }
          runScanForTarget(chosen, nextSelected === 'folder')
        } finally {
          if (!componentDisposedRef.current) setTargetPickerPending(null)
        }
      })()
      return
    }
    runScanForTarget(targetPath, selectedTarget === 'folder')
  }, [
    gateway,
    info,
    persistSandboxGrant,
    runScanForTarget,
    selectedTarget,
    target,
    targetPickerPending,
  ])

  const returnToStart = useCallback(() => {
    reviewRequestRef.current += 1
    receiptRequestRef.current += 1
    refreshRequestRef.current += 1
    treeRequestRef.current += 1
    resetTreeRequestState()
    listRequestRef.current += 1
    resetListRequestState()
    treemapRequestRef.current += 1
    selectionRequestRef.current += 1
    if (cachedSession !== null) clearSession()
    else resultSession?.dispose()
    resultSessionRef.current = null
    setResultSession(null)
    setTreeCache(null)
    setResultSummary(null)
    setTreeWindow(null)
    setTreeExpandedPaths([])
    setTreePageIndex(0)
    setTreePending(false)
    setTreeError(null)
    setTreeRevealPath(null)
    setTreeRevealFocus(false)
    setExplorerView('tree')
    setListPage(null)
    setListPageIndex(0)
    setListPending(false)
    setListError(null)
    listPageCacheRef.current.clear()
    bumpListCacheVersion((version) => version + 1)
    setResultMetadata(null)
    setTreemap(null)
    setGaps([])
    setGapTotal(0)
    setSelection(emptyResultSelection())
    setSelectionVersion(0)
    setSelectionView(emptySelectionView())
    setTreeSelectionStatuses([])
    setSelectionPending(false)
    selectionPendingRef.current = false
    setReviewItems([])
    setReviewSummary(null)
    setReviewSelection(null)
    setReviewOffset(0)
    setReviewPending(false)
    reviewPendingRef.current = false
    setReviewLoadError(null)
    setReviewLoadErrorOffset(null)
    setBatchOperation(null)
    treeWindowCacheRef.current.clear()
    reviewChunkCacheRef.current.clear()
    reviewTokenRef.current = null
    bumpTreeCacheVersion((version) => version + 1)
    setReceipt(null)
    setReport(null)
    setScanError(null)
    setBatchError(null)
    setSelectionNotice(null)
    setRefreshState('idle')
    setRefreshMode('full')
    setRefreshError(null)
    scanAbortRef.current?.abort()
    scanAbortRef.current = null
    scanStartedRef.current = false
    setPermanentConfirmed(false)
    setTreePending(false)
    setTreemapPending(false)
    setReceiptPending(false)
    setReviewPending(false)
    setBatchPending(false)
    batchPendingRef.current = false
    setBatchOperation(null)
    setPhase('pick')
  }, [resetListRequestState, resetTreeRequestState, resultSession])

  const cancelScan = useCallback(async () => {
    if (gateway === null || !scanStartedRef.current || cancelRequested) return
    setCancelRequested(true)
    try {
      const accepted = await gateway.cancel()
      if (!accepted) {
        setCancelRequested(false)
        setScanError(
          'No active scan was found; waiting for the current result.',
        )
      }
    } catch {
      setCancelRequested(false)
      setScanError('The scan could not be cancelled.')
    }
  }, [cancelRequested, gateway])

  const clearSelection = useCallback(() => {
    selectionRequestRef.current += 1
    reviewRequestRef.current += 1
    selectionPendingRef.current = false
    reviewPendingRef.current = false
    setSelection(emptyResultSelection())
    setSelectionVersion((version) => version + 1)
    setSelectionView(emptySelectionView())
    setTreeSelectionStatuses([])
    setSelectionPending(false)
    setReviewPending(false)
    setReviewLoadError(null)
    setReviewLoadErrorOffset(null)
    setSelectionNotice(null)
  }, [])

  const currentListCacheIdentity = useMemo(
    () =>
      explorerListCacheIdentity(resultMetadata?.scanId ?? 'session', filter),
    [filter, resultMetadata?.scanId],
  )
  listIdentityRef.current = currentListCacheIdentity
  listPageIndexRef.current = listPageIndex

  const selectionPaths = useMemo(() => {
    if (explorerView === 'list') {
      const listRows: ResultRow[] = []
      const seen = new Set<string>()
      const addRows = (rows: ReadonlyArray<ResultRow>): void => {
        for (const row of rows) {
          if (seen.has(row.path)) continue
          seen.add(row.path)
          listRows.push(row)
        }
      }
      if (listPage !== null) addRows(listPage.rows)
      for (const [key, cached] of listPageCacheRef.current) {
        if (
          key !==
          explorerListPageCacheKey(currentListCacheIdentity, cached.pageIndex)
        ) {
          continue
        }
        addRows(cached.rows)
      }
      return resultSelectionStatusPaths(listRows, treemap?.cells ?? [])
    }
    const treeRows =
      treeWindow === null ? [] : [treeWindow.root, ...treeWindow.rows]
    return resultSelectionStatusPaths(treeRows, treemap?.cells ?? [])
  }, [
    currentListCacheIdentity,
    explorerView,
    listCacheVersion,
    listPage,
    treemap,
    treeWindow,
  ])

  const selectionStatusByPath = useMemo(
    () => new Map(treeSelectionStatuses.map((status) => [status.path, status])),
    [treeSelectionStatuses],
  )

  const loadSelectionView = useCallback(
    async (nextSelection: ResultSelection, paths: string[]) => {
      const session = resultSession
      const cache = treeCache
      if (session === null || cache === null) return
      const requestId = ++selectionRequestRef.current
      selectionPendingRef.current = true
      setSelectionPending(true)
      try {
        const treeView = await loadExplorerTreeSelectionView(
          cache,
          nextSelection,
          paths,
        )
        if (
          componentDisposedRef.current ||
          requestId !== selectionRequestRef.current ||
          resultSessionRef.current !== session ||
          treeCacheRef.current !== cache
        ) {
          return
        }
        setTreeSelectionStatuses(treeView.statuses)
        setSelectionView(legacySelectionViewFromTree(treeView))
      } catch {
        if (
          !componentDisposedRef.current &&
          requestId === selectionRequestRef.current
        ) {
          setScanError('The cleanup selection could not be updated.')
        }
      } finally {
        if (
          !componentDisposedRef.current &&
          requestId === selectionRequestRef.current
        ) {
          selectionPendingRef.current = false
          setSelectionPending(false)
        }
      }
    },
    [resultSession, treeCache],
  )

  const publishTreeWindow = useCallback(
    (
      window: ResultTreeWindow,
      cacheKey: string,
      revealPath: string | null,
      requestedPageIndex: number,
      activatePage: boolean,
      requestedExpandedPaths: ReadonlyArray<string>,
    ): void => {
      const normalizedExpandedPaths = [
        ...new Set(
          revealPath === null
            ? window.expandedPaths
            : [
                ...window.expandedPaths,
                ...(window.reveal?.ancestorPaths ?? []),
              ],
        ),
      ].sort()
      const requestedPaths = [...new Set(requestedExpandedPaths)].sort()
      const expansionChanged =
        normalizedExpandedPaths.length !== requestedPaths.length ||
        normalizedExpandedPaths.some(
          (path, index) => path !== requestedPaths[index],
        )
      if (expansionChanged) setTreeExpandedPaths(normalizedExpandedPaths)

      const revealPageIndex =
        window.reveal?.visibleIndex === null ||
        window.reveal?.visibleIndex === undefined
          ? null
          : Math.floor(window.reveal.visibleIndex / RESULTS_PAGE_SIZE)
      if (activatePage) {
        if (revealPageIndex !== null && !expansionChanged) {
          setTreePageIndex(revealPageIndex)
        } else {
          setTreePageIndex(window.pageIndex)
        }
      }
      if (
        revealPath !== null &&
        !expansionChanged &&
        revealPageIndex === null &&
        treeRevealPathRef.current === revealPath
      ) {
        setTreeRevealPath(null)
        setTreeRevealFocus(false)
      }
      if (revealPath === null) {
        treeWindowCacheRef.current = setBoundedWindowValue(
          treeWindowCacheRef.current,
          cacheKey,
          window,
          RESULT_PAGE_CACHE_LIMIT,
        )
        bumpTreeCacheVersion((version) => version + 1)
      }
      if (activatePage || requestedPageIndex === treePageIndexRef.current) {
        setTreeWindow(window)
      }
    },
    [],
  )

  const loadTreeWindow = useCallback(
    async (
      nextFilter: Filter,
      requestedPageIndex: number,
      expandedPaths: ReadonlyArray<string>,
      nextSelection: ResultSelection,
      revealPath: string | null = null,
      activatePage = true,
    ): Promise<ResultTreeWindow | null> => {
      const session = resultSession
      if (session === null) return null
      const requestGeneration = treeRequestRef.current
      const identity = explorerTreeCacheIdentity(
        resultMetadata?.scanId ?? 'session',
        nextFilter,
        expandedPaths,
        selectionVersion,
      )
      const cacheKey = explorerTreePageCacheKey(identity, requestedPageIndex)
      const requestKey = `${requestGeneration}:${cacheKey}:${revealPath ?? ''}`
      setTreeError(null)
      const cached =
        revealPath === null
          ? treeWindowCacheRef.current.get(cacheKey)
          : undefined
      if (cached !== undefined) {
        publishTreeWindow(
          cached,
          cacheKey,
          revealPath,
          requestedPageIndex,
          activatePage,
          expandedPaths,
        )
        setTreePending(treePendingKeysRef.current.size > 0)
        return cached
      }
      const query = {
        filter: nextFilter,
        expandedPaths: [...expandedPaths],
        pageIndex: requestedPageIndex,
        selection: nextSelection,
        revealPath,
      }
      // A hot projection must paint before any asynchronous work starts.
      const peeked = treeCacheRef.current?.peekTreeWindow(query) ?? null
      if (peeked !== null) {
        publishTreeWindow(
          peeked,
          cacheKey,
          revealPath,
          requestedPageIndex,
          activatePage,
          expandedPaths,
        )
        return peeked
      }
      if (treeInFlightKeysRef.current.has(requestKey)) return null
      treeInFlightKeysRef.current.add(requestKey)
      treePendingKeysRef.current.add(requestKey)
      setTreePending(true)
      try {
        const window = await session.treeWindow(query)
        if (
          componentDisposedRef.current ||
          requestGeneration !== treeRequestRef.current ||
          resultSessionRef.current !== session ||
          treeIdentityRef.current !== identity ||
          (revealPath !== null && treeRevealPathRef.current !== revealPath)
        ) {
          return null
        }

        publishTreeWindow(
          window,
          cacheKey,
          revealPath,
          requestedPageIndex,
          activatePage,
          expandedPaths,
        )
        return window
      } catch (error) {
        if (
          !componentDisposedRef.current &&
          requestGeneration === treeRequestRef.current &&
          resultSessionRef.current === session &&
          treeIdentityRef.current === identity
        ) {
          const detail = error instanceof Error ? ` ${error.message}` : ''
          setTreeError(`The Explorer could not be loaded.${detail}`)
        }
        return null
      } finally {
        treeInFlightKeysRef.current.delete(requestKey)
        treePendingKeysRef.current.delete(requestKey)
        if (!componentDisposedRef.current) {
          setTreePending(treePendingKeysRef.current.size > 0)
        }
      }
    },
    [
      publishTreeWindow,
      resultMetadata?.scanId,
      resultSession,
      selectionVersion,
    ],
  )

  useEffect(() => {
    if (resultSession === null) {
      treeRequestRef.current += 1
      resetTreeRequestState()
      setTreeWindow(null)
      setTreePending(false)
      return
    }
    if (explorerView !== 'tree') return
    if (skipTreeLoadRef.current && treeRevealPath === null) {
      skipTreeLoadRef.current = false
      return
    }
    void loadTreeWindow(
      filter,
      treePageIndex,
      treeExpandedPaths,
      selection,
      treeRevealPath,
    )
  }, [
    explorerView,
    filter,
    loadTreeWindow,
    resetTreeRequestState,
    resultSession,
    selection,
    treeExpandedPaths,
    treePageIndex,
    treeRevealPath,
  ])

  const loadListPage = useCallback(
    async (
      nextFilter: Filter,
      requestedPageIndex: number,
      activatePage = true,
    ): Promise<ResultPage | null> => {
      const session = resultSession
      if (session === null) return null
      const requestGeneration = listRequestRef.current
      const identity = explorerListCacheIdentity(
        resultMetadata?.scanId ?? 'session',
        nextFilter,
      )
      const cacheKey = explorerListPageCacheKey(identity, requestedPageIndex)
      const requestKey = `${requestGeneration}:${cacheKey}`
      setListError(null)
      const cached = listPageCacheRef.current.get(cacheKey)
      if (cached !== undefined) {
        if (activatePage || requestedPageIndex === listPageIndexRef.current) {
          setListPage(cached)
        }
        setListPending(listPendingKeysRef.current.size > 0)
        return cached
      }
      if (listInFlightKeysRef.current.has(requestKey)) return null
      listInFlightKeysRef.current.add(requestKey)
      listPendingKeysRef.current.add(requestKey)
      setListPending(true)
      try {
        const page = await session.page(nextFilter, requestedPageIndex)
        if (
          componentDisposedRef.current ||
          requestGeneration !== listRequestRef.current ||
          resultSessionRef.current !== session ||
          listIdentityRef.current !== identity
        ) {
          return null
        }
        const resolvedKey = explorerListPageCacheKey(identity, page.pageIndex)
        listPageCacheRef.current = setBoundedWindowValue(
          listPageCacheRef.current,
          resolvedKey,
          page,
          RESULT_PAGE_CACHE_LIMIT,
        )
        bumpListCacheVersion((version) => version + 1)
        if (activatePage || requestedPageIndex === listPageIndexRef.current) {
          setListPageIndex(page.pageIndex)
          setListPage(page)
        }
        return page
      } catch (error) {
        if (
          !componentDisposedRef.current &&
          requestGeneration === listRequestRef.current &&
          resultSessionRef.current === session &&
          listIdentityRef.current === identity
        ) {
          const detail = error instanceof Error ? ` ${error.message}` : ''
          setListError(`The Explorer could not be loaded.${detail}`)
        }
        return null
      } finally {
        listInFlightKeysRef.current.delete(requestKey)
        listPendingKeysRef.current.delete(requestKey)
        if (!componentDisposedRef.current) {
          setListPending(listPendingKeysRef.current.size > 0)
        }
      }
    },
    [resultMetadata?.scanId, resultSession],
  )

  useEffect(() => {
    if (resultSession === null) {
      listRequestRef.current += 1
      resetListRequestState()
      setListPage(null)
      setListPending(false)
      return
    }
    if (explorerView !== 'list') return
    void loadListPage(filter, listPageIndex, true)
  }, [
    explorerView,
    filter,
    listPageIndex,
    loadListPage,
    resetListRequestState,
    resultSession,
  ])

  const changeFilter = useCallback((nextFilter: Filter) => {
    setScanError(null)
    setFilter(nextFilter)
    setExplorerView(defaultExplorerViewForFilter(nextFilter))
    setTreePageIndex(0)
    setListPageIndex(0)
    setListError(null)
    setTreeError(null)
    setTreeRevealPath(null)
    setTreeRevealFocus(false)
  }, [])

  const changeExplorerView = useCallback((nextView: ExplorerViewMode) => {
    setScanError(null)
    setExplorerView(nextView)
    if (nextView === 'list') {
      setListError(null)
      setTreeRevealPath(null)
      setTreeRevealFocus(false)
    } else {
      setTreeError(null)
    }
  }, [])

  const showInTree = useCallback((path: string) => {
    setScanError(null)
    setTreeError(null)
    setExplorerView('tree')
    setTreeRevealFocus(true)
    setTreeRevealPath(path)
  }, [])

  const loadCurrentListPage = useCallback(
    (pageIndex: number, activatePage = true) =>
      loadListPage(filter, pageIndex, activatePage),
    [filter, loadListPage],
  )

  const retryList = useCallback(() => {
    if (listPending) return
    void loadListPage(filter, listPageIndex, true)
  }, [filter, listPageIndex, listPending, loadListPage])

  const loadCurrentTreePage = useCallback(
    (pageIndex: number, activatePage = true) =>
      loadTreeWindow(
        filter,
        pageIndex,
        treeExpandedPaths,
        selection,
        null,
        activatePage,
      ),
    [filter, loadTreeWindow, selection, treeExpandedPaths],
  )

  const retryTree = useCallback(() => {
    if (treePending) return
    void loadTreeWindow(
      filter,
      treePageIndex,
      treeExpandedPaths,
      selection,
      treeRevealPath,
    )
  }, [
    filter,
    loadTreeWindow,
    selection,
    treeExpandedPaths,
    treePageIndex,
    treePending,
    treeRevealPath,
  ])

  const currentTreeCacheIdentity = useMemo(
    () =>
      explorerTreeCacheIdentity(
        resultMetadata?.scanId ?? 'session',
        filter,
        treeExpandedPaths,
        selectionVersion,
      ),
    [filter, resultMetadata?.scanId, selectionVersion, treeExpandedPaths],
  )
  treeIdentityRef.current = currentTreeCacheIdentity
  treeRevealPathRef.current = treeRevealPath
  treePageIndexRef.current = treePageIndex
  treeCacheRef.current = treeCache
  treeWindowRef.current = treeWindow
  selectionRef.current = selection

  const completeTreeReveal = useCallback((path: string) => {
    if (treeRevealPathRef.current !== path) return
    skipTreeLoadRef.current = true
    setTreeRevealPath(null)
    setTreeRevealFocus(false)
    setTreeWindow((current) =>
      current === null || current.reveal === null
        ? current
        : { ...current, reveal: null },
    )
  }, [])

  useEffect(() => {
    prewarmedKeysRef.current.clear()
    prewarmedChildrenKeysRef.current.clear()
    if (prewarmTimerRef.current !== null) {
      window.clearTimeout(prewarmTimerRef.current)
      prewarmTimerRef.current = null
    }
  }, [treeCache])

  useEffect(
    () => () => {
      if (prewarmTimerRef.current !== null) {
        window.clearTimeout(prewarmTimerRef.current)
        prewarmTimerRef.current = null
      }
    },
    [],
  )

  // Speculative warmup stays bounded: hover-warmed layouts skip re-warming on
  // expand, and child warming is keyed independently of cleanup selection.
  useEffect(() => {
    const cache = treeCache
    if (
      explorerView !== 'tree' ||
      cache === null ||
      treeWindow === null ||
      treeRevealPath !== null
    ) {
      return
    }
    const windowKey = explorerPrewarmKey(
      treeWindow.filter,
      treeWindow.expandedPaths,
      treeWindow.pageIndex,
      selection,
    )
    if (prewarmedKeysRef.current.has(windowKey)) return
    if (prewarmedKeysRef.current.size >= EXPLORER_PREWARM_KEY_LIMIT) {
      prewarmedKeysRef.current.clear()
    }
    prewarmedKeysRef.current.add(windowKey)

    const prewarmBudget = detectExplorerPrewarmBudget()
    const plan = explorerInitialPrewarmPlan(
      treeWindow,
      selection,
      prewarmBudget.folderLimit,
      prewarmBudget.warmNeighborPages,
    )
    const childrenKey = explorerChildrenPrewarmKey(
      treeWindow.filter,
      treeWindow.expandedPaths,
      treeWindow.pageIndex,
    )
    if (!prewarmedChildrenKeysRef.current.has(childrenKey)) {
      if (prewarmedChildrenKeysRef.current.size >= EXPLORER_PREWARM_KEY_LIMIT) {
        prewarmedChildrenKeysRef.current.clear()
      }
      prewarmedChildrenKeysRef.current.add(childrenKey)
      if (plan.childrenQueries.length > 0) {
        cache.prefetchChildren(plan.childrenQueries)
      }
    }
    for (const query of plan.windowQueries) cache.prefetchTreeWindow(query)
  }, [explorerView, selection, treeCache, treeRevealPath, treeWindow])

  const prewarmFolder = useCallback((path: string) => {
    const cache = treeCacheRef.current
    const current = treeWindowRef.current
    if (cache === null || current === null) return
    if (current.expandedPaths.includes(path)) return
    if (prewarmTimerRef.current !== null) {
      window.clearTimeout(prewarmTimerRef.current)
    }
    prewarmTimerRef.current = window.setTimeout(() => {
      prewarmTimerRef.current = null
      const activeCache = treeCacheRef.current
      const activeWindow = treeWindowRef.current
      if (
        activeCache === null ||
        activeCache !== cache ||
        activeWindow === null ||
        componentDisposedRef.current
      ) {
        return
      }
      const query = explorerExpansionPrewarmQuery(
        activeWindow,
        path,
        selectionRef.current,
      )
      if (query === null) return
      const key = explorerPrewarmKey(
        query.filter,
        query.expandedPaths,
        query.pageIndex,
        query.selection,
      )
      if (prewarmedKeysRef.current.has(key)) return
      if (prewarmedKeysRef.current.size >= EXPLORER_PREWARM_KEY_LIMIT) {
        prewarmedKeysRef.current.clear()
      }
      prewarmedKeysRef.current.add(key)
      const childrenKey = explorerChildrenPrewarmKey(
        query.filter,
        query.expandedPaths,
        query.pageIndex,
      )
      if (prewarmedChildrenKeysRef.current.size >= EXPLORER_PREWARM_KEY_LIMIT) {
        prewarmedChildrenKeysRef.current.clear()
      }
      prewarmedChildrenKeysRef.current.add(childrenKey)
      activeCache.prefetchTreeWindow(query)
    }, detectExplorerPrewarmBudget().hoverDelayMs)
  }, [])

  useEffect(() => {
    if (resultSession === null) {
      selectionRequestRef.current += 1
      selectionPendingRef.current = false
      setSelectionView(emptySelectionView())
      setTreeSelectionStatuses([])
      setSelectionPending(false)
      return
    }
    void loadSelectionView(selection, selectionPaths)
  }, [loadSelectionView, resultSession, selection, selectionPaths])

  const commitSelection = useCallback(
    (nextSelection: ResultSelection, notice: string | null = null) => {
      if (
        resultSession === null ||
        resultMetadata?.scanId === null ||
        reviewPendingRef.current
      ) {
        return
      }
      selectionPendingRef.current = true
      setSelectionPending(true)
      setSelection(nextSelection)
      setSelectionVersion((version) => version + 1)
      setSelectionNotice(notice)
    },
    [resultMetadata?.scanId, resultSession],
  )

  const toggleSelection = useCallback(
    (row: ResultRow | ResultTreeRow, checked?: boolean) => {
      if (!row.deletionAuthorized || ('selectable' in row && !row.selectable)) {
        setSelectionNotice(
          `${row.path} cannot be selected because the latest scan did not authorize cleanup for it.`,
        )
        return
      }
      const status = selectionStatusByPath.get(row.path)
      const rowState =
        'selectionState' in row ? row.selectionState : status?.state
      const includedByPath =
        'includedByPath' in row ? row.includedByPath : status?.includedByPath
      const includedByName =
        'includedByName' in row ? row.includedByName : status?.includedByName
      if (rowState === 'included') {
        setSelectionNotice(
          `${row.path} is included via ${includedByName ?? includedByPath ?? 'a selected parent'}. Deselect that parent to change this item.`,
        )
        return
      }
      const caseInsensitive =
        info?.platform === 'win32' || info?.platform === 'darwin'
      if (
        checked === false ||
        rowState === 'selected' ||
        selection.includedPaths.includes(row.path)
      ) {
        commitSelection(
          deselectResultPath(selection, row.path, caseInsensitive),
        )
        return
      }
      commitSelection(includeResultPath(selection, row.path, caseInsensitive))
    },
    [commitSelection, info?.platform, selection, selectionStatusByPath],
  )

  const deselectParent = useCallback(
    (path: string) => {
      const caseInsensitive =
        info?.platform === 'win32' || info?.platform === 'darwin'
      commitSelection(
        deselectResultPath(selection, path, caseInsensitive),
        null,
      )
    },
    [commitSelection, info?.platform, selection],
  )

  const selectCurrentWindow = useCallback(
    (
      windowRows: ReadonlyArray<ResultRow | ResultTreeRow>,
      checked: boolean,
    ) => {
      const rows = windowRows.filter(
        (row) =>
          row.deletionAuthorized && (!('selectable' in row) || row.selectable),
      )
      const caseInsensitive =
        info?.platform === 'win32' || info?.platform === 'darwin'
      const nextSelection = rows.reduce((current, row) => {
        if (checked)
          return includeResultPath(current, row.path, caseInsensitive)
        const state =
          'selectionState' in row
            ? row.selectionState
            : selectionStatusByPath.get(row.path)?.state
        return state === 'included'
          ? current
          : deselectResultPath(current, row.path, caseInsensitive)
      }, selection)
      const hasOffPageParent = rows.some((row) => {
        const status =
          'selectionState' in row
            ? {
                state: row.selectionState,
                includedByPath: row.includedByPath,
              }
            : selectionStatusByPath.get(row.path)
        return (
          status?.state === 'included' &&
          !rows.some((candidate) => candidate.path === status.includedByPath)
        )
      })
      commitSelection(
        nextSelection,
        !checked && hasOffPageParent
          ? 'Items included through an off-page parent remain selected. Use Deselect parent on an included row to remove that folder.'
          : null,
      )
    },
    [commitSelection, info?.platform, selection, selectionStatusByPath],
  )

  const selectAllMatching = useCallback(() => {
    const caseInsensitive =
      info?.platform === 'win32' || info?.platform === 'darwin'
    commitSelection(
      includeMatchingFilter(selection, filter, caseInsensitive),
      'All eligible matching results across all pages are selected. Changing filters will not change this selection.',
    )
  }, [commitSelection, filter, info?.platform, selection])

  const toggleMatchingFilter = useCallback(
    (
      targetFilter: Filter,
      checked: boolean,
      loadedPaths: ReadonlyArray<string> = [],
    ) => {
      const caseInsensitive =
        info?.platform === 'win32' || info?.platform === 'darwin'
      if (checked) {
        commitSelection(
          includeMatchingFilter(selection, targetFilter, caseInsensitive),
          targetFilter === 'safe'
            ? null
            : 'All eligible matching results across all pages are selected. Changing filters will not change this selection.',
        )
        return
      }
      commitSelection(
        removeMatchingFilter(
          selection,
          targetFilter,
          caseInsensitive,
          loadedPaths,
        ),
        null,
      )
    },
    [commitSelection, info?.platform, selection],
  )

  const selectSafeToClean = useCallback(() => {
    const caseInsensitive =
      info?.platform === 'win32' || info?.platform === 'darwin'
    commitSelection(
      includeMatchingFilter(selection, 'safe', caseInsensitive),
      null,
    )
    changeFilter('safe')
  }, [changeFilter, commitSelection, info?.platform, selection])

  const loadTreemap = useCallback(
    async (path: string, detail: TreemapDetail) => {
      const session = resultSession
      if (session === null) return
      const requestId = ++treemapRequestRef.current
      treemapTargetRef.current = path
      setScanError(null)
      setTreemapDetail(detail)
      setTreemapPending(true)
      try {
        const view = await session.treemap(path, detail)
        if (
          !componentDisposedRef.current &&
          requestId === treemapRequestRef.current &&
          resultSessionRef.current === session
        ) {
          setTreemap(view)
        }
      } catch {
        if (
          !componentDisposedRef.current &&
          requestId === treemapRequestRef.current &&
          resultSessionRef.current === session
        ) {
          setScanError('The requested folder map could not be loaded.')
        }
      } finally {
        if (
          !componentDisposedRef.current &&
          requestId === treemapRequestRef.current &&
          resultSessionRef.current === session
        ) {
          setTreemapPending(false)
        }
      }
    },
    [resultSession],
  )

  // Collapsing a folder that contains the active treemap target re-roots the
  // treemap to that folder and retires the descendant reveal, so the reveal
  // cannot re-expand the branch that the user just collapsed.
  const toggleTreeExpanded = useCallback(
    (path: string) => {
      const collapsing = treeExpandedPaths.includes(path)
      setTreeExpandedPaths((current) =>
        current.includes(path)
          ? current.filter((item) => item !== path)
          : [...current, path],
      )
      if (!collapsing || treemap === null) return
      const caseInsensitive =
        info?.platform === 'win32' || info?.platform === 'darwin'
      const treemapTarget =
        treemapPending && treemapTargetRef.current !== null
          ? treemapTargetRef.current
          : treemap.rootPath
      if (resultPathIsProperDescendant(path, treemapTarget, caseInsensitive)) {
        setTreeRevealFocus(true)
        setTreeRevealPath(path)
        void loadTreemap(path, treemapDetail)
        return
      }
      const reveal = treeRevealPathRef.current
      if (
        reveal !== null &&
        resultPathIsProperDescendant(path, reveal, caseInsensitive)
      ) {
        setTreeRevealPath(null)
        setTreeRevealFocus(false)
      }
    },
    [
      info?.platform,
      loadTreemap,
      treemap,
      treemapDetail,
      treemapPending,
      treeExpandedPaths,
    ],
  )

  const openReceipt = useCallback(
    async (path: string) => {
      const session = resultSession
      if (session === null) return
      const requestId = ++receiptRequestRef.current
      receiptReturnFocusRef.current =
        document.activeElement instanceof HTMLElement
          ? document.activeElement
          : null
      setScanError(null)
      setReceipt(null)
      setReceiptPending(true)
      try {
        const item = await session.receipt(path)
        if (
          !componentDisposedRef.current &&
          requestId === receiptRequestRef.current &&
          resultSessionRef.current === session
        ) {
          if (item === null) {
            setScanError('The selected item no longer exists in these results.')
          } else {
            setReceipt(item)
          }
        }
      } catch {
        if (
          !componentDisposedRef.current &&
          requestId === receiptRequestRef.current &&
          resultSessionRef.current === session
        ) {
          setScanError('The item receipt could not be loaded.')
        }
      } finally {
        if (
          !componentDisposedRef.current &&
          requestId === receiptRequestRef.current &&
          resultSessionRef.current === session
        ) {
          setReceiptPending(false)
        }
      }
    },
    [resultSession],
  )

  const closeReceipt = useCallback(() => {
    receiptRequestRef.current += 1
    setReceiptPending(false)
    setReceipt(null)
    const returnFocus = receiptReturnFocusRef.current
    receiptReturnFocusRef.current = null
    window.requestAnimationFrame(() => {
      if (isFocusableRestoreTarget(returnFocus)) returnFocus.focus()
      else focusVisibleDestination()
    })
  }, [])

  const loadReviewChunk = useCallback(
    async (
      selectionToReview: ResultSelection,
      requestedOffset: number,
      enterReview: boolean,
    ): Promise<CleanupReviewBatch | null> => {
      const session = resultSession
      if (session === null || reviewPendingRef.current) return null
      if (enterReview) {
        reviewChunkCacheRef.current.clear()
        reviewTokenRef.current = null
        setReviewLoadError(null)
        setReviewLoadErrorOffset(null)
      }

      const cacheKey = `${requestedOffset}`
      const cached = enterReview
        ? undefined
        : reviewChunkCacheRef.current.get(cacheKey)
      const applyBatch = (batch: CleanupReviewBatch): void => {
        if (batch.reviewToken !== undefined) {
          reviewTokenRef.current = batch.reviewToken
        }
        setReviewSelection(selectionToReview)
        setReviewItems(batch.items)
        setReviewSummary({
          total: batch.total,
          included: batch.items.length,
          estimatedBytes: batch.estimatedBytes,
          hasReviewItems: batch.hasReviewItems,
          permanentAllowed: batch.permanentAllowed,
          categories: batch.categories,
        })
        if (!batch.permanentAllowed) setPermanentConfirmed(false)
        setReviewOffset(batch.offset)
        if (enterReview) setPhase('review')
      }
      if (cached !== undefined) {
        applyBatch(cached)
        setReviewLoadError(null)
        setReviewLoadErrorOffset(null)
        return cached
      }

      const requestId = ++reviewRequestRef.current
      reviewPendingRef.current = true
      setReviewPending(true)
      setScanError(null)
      setReviewSelection(selectionToReview)
      setReviewLoadError(null)
      setReviewLoadErrorOffset(null)
      try {
        const batch = await session.reviewSelectionChunk(
          selectionToReview,
          requestedOffset,
        )
        if (
          componentDisposedRef.current ||
          requestId !== reviewRequestRef.current ||
          resultSessionRef.current !== session
        ) {
          return null
        }
        if (batch.items.length === 0 && batch.nextOffset !== null) {
          throw new Error(
            'Cleanup review returned an empty non-terminal batch.',
          )
        }
        if (batch.total === 0 || batch.items.length === 0) {
          setScanError('No cleanup items remain in this selection.')
          return null
        }
        reviewChunkCacheRef.current = setBoundedWindowValue(
          reviewChunkCacheRef.current,
          cacheKey,
          batch,
          REVIEW_CHUNK_CACHE_LIMIT,
        )
        applyBatch(batch)
        setReviewLoadError(null)
        setReviewLoadErrorOffset(null)
        return batch
      } catch (error) {
        if (
          !componentDisposedRef.current &&
          requestId === reviewRequestRef.current &&
          resultSessionRef.current === session
        ) {
          const detail = error instanceof Error ? ` ${error.message}` : ''
          setReviewLoadError(
            `Review window ${requestedOffset + 1}–${requestedOffset + CLEANUP_REVIEW_BATCH_SIZE} could not be loaded.${detail}`,
          )
          setReviewLoadErrorOffset(requestedOffset)
        }
        return null
      } finally {
        if (
          !componentDisposedRef.current &&
          requestId === reviewRequestRef.current
        ) {
          reviewPendingRef.current = false
          setReviewPending(false)
        }
      }
    },
    [resultSession],
  )

  const retryReview = useCallback(() => {
    if (reviewSelection === null || reviewPendingRef.current) return
    const requestedOffset = reviewLoadErrorOffset ?? 0
    void loadReviewChunk(reviewSelection, requestedOffset, phase !== 'review')
  }, [loadReviewChunk, phase, reviewLoadErrorOffset, reviewSelection])

  const openReview = useCallback(() => {
    if (
      resultSession === null ||
      selectionView.summary.selectedCount === 0 ||
      reviewPendingRef.current
    )
      return
    if (resultMetadata?.scanId === null) {
      setScanError(
        'Cleanup requires a complete current scan. Partial results remain available for review only.',
      )
      return
    }
    setPermanentConfirmed(false)
    setBatchError(null)
    setReviewLoadError(null)
    setReviewLoadErrorOffset(null)
    void loadReviewChunk(selection, 0, true)
  }, [
    loadReviewChunk,
    resultMetadata?.scanId,
    resultSession,
    selection,
    selectionView.summary.selectedCount,
  ])

  const refreshResults = useCallback(
    async (showResults = false, preferIncremental = false) => {
      if (gateway === null) return
      const requestId = ++refreshRequestRef.current
      const controller = new AbortController()
      scanAbortRef.current?.abort()
      scanAbortRef.current = controller
      scanStartedRef.current = true
      reviewRequestRef.current += 1
      receiptRequestRef.current += 1
      treeRequestRef.current += 1
      resetTreeRequestState()
      listRequestRef.current += 1
      resetListRequestState()
      treemapRequestRef.current += 1
      selectionRequestRef.current += 1
      reviewPendingRef.current = false
      resultSessionRef.current = null
      setReceipt(null)
      setReceiptPending(false)
      setReviewPending(false)
      setReviewLoadError(null)
      setReviewLoadErrorOffset(null)
      setBatchError(null)
      setTreeWindow(null)
      setTreeExpandedPaths([])
      setTreePageIndex(0)
      setTreePending(false)
      setTreeError(null)
      setTreeRevealPath(null)
      setTreeRevealFocus(false)
      setSelectionVersion(0)
      setRefreshState('pending')
      setRefreshMode(
        preferIncremental && gateway.refreshAfterMutation !== undefined
          ? 'incremental'
          : 'full',
      )
      setRefreshError(null)
      const targetPath = activeTargetPath(selectedTarget, target, info)
      setProgress({
        entriesSeen: 0,
        bytesSeen: 0,
        currentDir: targetPath,
        phase: 'walking',
      })
      const isCancelled = () =>
        componentDisposedRef.current ||
        controller.signal.aborted ||
        requestId !== refreshRequestRef.current
      try {
        const scanRequest = {
          target: targetPath,
          staleDays: settings.staleDays,
          largeMb: settings.largeMb,
          retainAllFiles: selectedTarget === 'folder',
        }
        const resolved = await resolveRefreshedScanSource({
          gateway,
          request: scanRequest,
          preferIncremental,
          isCancelled,
          onModeChange: (mode) => {
            if (!isCancelled()) setRefreshMode(mode)
          },
          onProgress: (snapshot) => {
            if (!isCancelled()) setProgress(snapshot)
          },
        })
        if (resolved === null || isCancelled()) {
          return
        }
        const created = await createResultSession(
          resolved.source,
          settings,
          (activity) => {
            if (isCancelled()) {
              return
            }
            setProgress((current) => ({
              ...current,
              phase: activity.phase,
              processedItems: activity.processed,
              totalItems: activity.total,
            }))
          },
          controller.signal,
        )
        if (isCancelled()) {
          created.session.dispose()
          return
        }
        if (cachedSession !== null) clearSession()
        else resultSession?.dispose()
        setTreeCache(null)
        treeWindowCacheRef.current.clear()
        reviewChunkCacheRef.current.clear()
        reviewTokenRef.current = null
        bumpTreeCacheVersion((version) => version + 1)
        const metadata: ResultMetadata = {
          scanId: created.initial.scanId,
          unknownGapTotal: created.initial.unknownGapTotal,
          policySkips: created.initial.policySkips,
          cancelled: created.initial.cancelled,
          incomplete: created.initial.incomplete,
        }
        const refreshedGaps = created.initial.gaps.map((gap) => ({
          path: gap.path,
          status: gap.status,
        }))
        setResultSession(created.session)
        setTreeCache(created.treeCache)
        setResultSummary(created.initial.summary)
        setTreeWindow(null)
        setTreeExpandedPaths([])
        setTreePageIndex(0)
        setTreePending(false)
        setTreeError(null)
        setTreeRevealPath(null)
        setTreeRevealFocus(false)
        setExplorerView('tree')
        setListPage(created.initial.page)
        setListPageIndex(0)
        setListPending(false)
        setListError(null)
        listPageCacheRef.current = setBoundedWindowValue(
          new Map(),
          explorerListPageCacheKey(
            explorerListCacheIdentity(
              created.initial.scanId ?? 'session',
              'all',
            ),
            0,
          ),
          created.initial.page,
          RESULT_PAGE_CACHE_LIMIT,
        )
        bumpListCacheVersion((version) => version + 1)
        setTreemap(created.initial.treemap)
        setTreemapDetail(created.initial.treemap.detail)
        setGaps(refreshedGaps)
        setGapTotal(created.initial.gapTotal)
        setResultMetadata(metadata)
        setFilter('all')
        setSelection(emptyResultSelection())
        setSelectionVersion(0)
        setSelectionView(emptySelectionView())
        setTreeSelectionStatuses([])
        setSelectionPending(false)
        selectionPendingRef.current = false
        if (created.initial.scanId === null) {
          setRefreshState('partial')
          setRefreshError(
            'The rescan is incomplete. Its results are available for review, but retry needs a complete scan.',
          )
        } else {
          setRefreshState('ready')
        }
        if (showResults) {
          setReviewItems([])
          setReviewSummary(null)
          setReviewSelection(null)
          setReviewOffset(0)
          reviewChunkCacheRef.current.clear()
          reviewTokenRef.current = null
          setPermanentConfirmed(false)
          setPhase('results')
        }
      } catch (error) {
        if (
          componentDisposedRef.current ||
          controller.signal.aborted ||
          requestId !== refreshRequestRef.current
        ) {
          return
        }
        setRefreshState('error')
        setRefreshError(
          error instanceof Error
            ? `The automatic rescan failed: ${error.message}`
            : 'The automatic rescan failed.',
        )
      } finally {
        if (
          !componentDisposedRef.current &&
          requestId === refreshRequestRef.current
        ) {
          scanStartedRef.current = false
          if (scanAbortRef.current === controller) scanAbortRef.current = null
        }
      }
    },
    [
      gateway,
      info,
      resetTreeRequestState,
      resultSession,
      selectedTarget,
      settings,
      target,
    ],
  )

  const runBatch = useCallback(
    async (
      mode: 'trash' | 'permanent',
      items?: CleanupReviewItem[],
      retry = false,
    ) => {
      if (gateway === null || batchPendingRef.current) return
      if (items !== undefined && items.length === 0) return
      const previous = retry ? report : null
      const groupId = previous?.groupId
      if (retry && (groupId === null || groupId === undefined)) {
        setReport((current) =>
          current === null
            ? null
            : {
                ...current,
                retryUnavailableReason:
                  'Retry unavailable: the cleanup group is no longer available.',
              },
        )
        return
      }
      const scanId = resultMetadata?.scanId
      const receiptAttempted = retry
        ? (previous?.attempted ?? 0)
        : (items?.length ?? reviewSummary?.total ?? 0)
      if (scanId === null || scanId === undefined) {
        const message =
          'Fresh complete results are required. Wait for the automatic rescan or start a new scan.'
        setBatchError(message)
        setReport(
          cleanupFailureReceipt({
            mode,
            attempted: receiptAttempted,
            message,
            outcome: 'blocked',
            previous,
            retry,
          }),
        )
        closeReceipt()
        setPhase('report')
        void refreshResults()
        return
      }
      batchPendingRef.current = true
      setBatchPending(true)
      setBatchOperation(retry ? 'retry' : 'cleanup')
      setBatchError(null)
      setScanError(null)
      // For permanent delete, keep cached authority and scanId intact until the
      // native confirmation dialog resolves so cancelling it preserves the
      // review screen cleanly without forcing a rescan.
      if (mode !== 'permanent') {
        invalidateCachedAuthority()
        setResultMetadata((current) =>
          current === null ? null : { ...current, scanId: null },
        )
      }
      try {
        const selectionOutcome = retry
          ? await gateway.retryFailed({
              scanId,
              groupId: groupId ?? '',
            })
          : items === undefined
            ? await gateway.executeSelection({
                scanId,
                selection: reviewSelection ?? selection,
                mode,
                reviewToken: reviewTokenRef.current ?? undefined,
              })
            : null
        const batchOutcome =
          !retry && items !== undefined
            ? await gateway.executeBatch({
                scanId,
                items,
                mode,
                reviewToken: items[0]?.reviewToken,
              })
            : null
        if (mode === 'permanent') {
          invalidateCachedAuthority()
          setResultMetadata((current) =>
            current === null ? null : { ...current, scanId: null },
          )
        }
        reviewTokenRef.current = null
        const failures =
          selectionOutcome?.failures ?? batchOutcome?.failures ?? []
        const skipped = selectionOutcome?.skipped ?? batchOutcome?.skipped ?? []
        const moved = selectionOutcome?.moved ?? batchOutcome?.movedCount ?? 0
        const bytes =
          selectionOutcome?.bytesAffected ?? batchOutcome?.bytesAffected ?? 0
        const attempted = retry
          ? (previous?.attempted ?? selectionOutcome?.requested ?? 0)
          : (selectionOutcome?.requested ?? items?.length ?? 0)
        const processed = retry
          ? selectionOutcome?.incomplete === true
            ? (selectionOutcome.processed ?? 0)
            : Math.max(
                previous?.processed ?? 0,
                selectionOutcome?.processed ?? 0,
              )
          : (selectionOutcome?.processed ?? items?.length ?? 0)
        const failureCount =
          selectionOutcome?.failureCount ?? batchOutcome?.failureCount ?? 0
        const retryableFailures =
          selectionOutcome?.retryableFailures ??
          batchOutcome?.retryableFailures ??
          0
        const skippedCount =
          (previous?.skippedCount ?? 0) +
          (selectionOutcome?.skippedCount ?? batchOutcome?.skippedCount ?? 0)
        const reportGroupId = selectionOutcome?.groupId ?? groupId ?? null
        const incomplete =
          (previous?.incomplete ?? false) ||
          (selectionOutcome?.incomplete ?? false)
        const incompleteReason =
          selectionOutcome?.incompleteReason ??
          previous?.incompleteReason ??
          null
        const warning =
          selectionOutcome?.warning ??
          batchOutcome?.warning ??
          previous?.warning ??
          null
        clearSession()
        setResultSession(null)
        setTreeCache(null)
        setReport({
          moved: (previous?.moved ?? 0) + moved,
          bytes: (previous?.bytes ?? 0) + bytes,
          failures,
          failureCount,
          retryableFailures,
          skipped: [...(previous?.skipped ?? []), ...skipped].slice(0, 100),
          skippedCount,
          mode,
          attempted,
          processed,
          groupId: reportGroupId,
          outcome: 'confirmed',
          incomplete,
          incompleteReason,
          warning,
          retryUnavailableReason: null,
          restoreState: 'idle',
          restoreCount: null,
          restoreError: null,
        })
        setSelection(emptyResultSelection())
        setSelectionView(emptySelectionView())
        setSelectionPending(false)
        selectionPendingRef.current = false
        setPermanentConfirmed(false)
        closeReceipt()
        setPhase('report')
        if (
          moved === 0 &&
          failureCount === 0 &&
          skippedCount === 0 &&
          !incomplete
        ) {
          setRefreshMode('incremental')
          setRefreshState('ready')
        } else {
          void refreshResults(
            false,
            !incomplete &&
              failureCount === 0 &&
              (moved > 0 || skippedCount > 0),
          )
        }
      } catch (error) {
        const rawMessage =
          error instanceof Error ? error.message : String(error)
        if (
          mode === 'permanent' &&
          isPermanentDeleteCancelledMessage(rawMessage)
        ) {
          return
        }
        if (mode === 'permanent') {
          invalidateCachedAuthority()
          setResultMetadata((current) =>
            current === null ? null : { ...current, scanId: null },
          )
        }
        reviewTokenRef.current = null
        const message =
          error instanceof Error ? error.message : 'The cleanup failed.'
        const unconfirmedMessage = `The cleanup result could not be confirmed: ${message} Fresh results are required before another cleanup.`
        setReport(
          cleanupFailureReceipt({
            mode,
            attempted: receiptAttempted,
            message,
            outcome: 'unconfirmed',
            previous,
            retry,
          }),
        )
        setBatchError(
          retry ? `Retry unavailable: ${message}` : unconfirmedMessage,
        )
        setScanError(
          retry
            ? `Retry unavailable: ${message}`
            : `${unconfirmedMessage} Pangkas Byte is refreshing the scan target before allowing another cleanup.`,
        )
        closeReceipt()
        setPhase('report')
        void refreshResults()
      } finally {
        batchPendingRef.current = false
        setBatchPending(false)
        setBatchOperation(null)
      }
    },
    [
      closeReceipt,
      gateway,
      refreshResults,
      report,
      resultMetadata?.scanId,
      reviewSummary?.total,
      reviewSelection,
      selection,
    ],
  )

  const cleanReviewItem = useCallback(
    (item: TriageItem) =>
      runBatch('trash', [
        { ...item, estimatedCleanupBytes: item.logicalBytes },
      ]),
    [runBatch],
  )

  const chooseTarget = useCallback(
    async (kind: 'volume' | 'folder') => {
      if (
        gateway === null ||
        gateway.kind !== 'desktop' ||
        targetPickerPending !== null
      )
        return
      setTargetPickerPending(kind)
      const defaultPath = kind === 'volume' ? volumeRoot(info) : target
      try {
        const chosen = await Effect.runPromise(
          pickFolder(defaultPath).pipe(
            Effect.tapCause((cause) =>
              Effect.logError(cause).pipe(
                Effect.annotateLogs({
                  component: 'scanner-target-picker',
                  boundary: 'tauri-directory-dialog',
                }),
              ),
            ),
          ),
        ).catch(() => null)
        if (chosen !== null) {
          await persistSandboxGrant(chosen)
          setTarget(chosen)
          setSelectedTarget(kind)
        }
      } finally {
        setTargetPickerPending(null)
      }
    },
    [gateway, info, persistSandboxGrant, target, targetPickerPending],
  )

  const restoreLast = useCallback(async () => {
    if (
      gateway === null ||
      report === null ||
      report.mode !== 'trash' ||
      report.moved === 0 ||
      batchPendingRef.current ||
      report.restoreState === 'pending' ||
      refreshState === 'pending'
    ) {
      return
    }
    batchPendingRef.current = true
    setBatchPending(true)
    setBatchOperation('restore')
    setReport((current) =>
      current === null
        ? null
        : {
            ...current,
            restoreState: 'pending',
            restoreCount: null,
            restoreError: null,
          },
    )
    try {
      const restored = await gateway.restoreLastCleanup()
      const restoreIssues = [...restored.failures, ...restored.skipped]
      const restoreIssueCount = restored.failureCount + restored.skippedCount
      setReport((current) =>
        current === null
          ? null
          : {
              ...current,
              restoreState: restoreIssueCount === 0 ? 'success' : 'error',
              restoreCount: restored.movedCount,
              warning: restored.warning ?? current.warning,
              restoreError:
                restoreIssueCount === 0
                  ? null
                  : `${restored.movedCount.toLocaleString()} item${restored.movedCount === 1 ? '' : 's'} restored. ${restoreIssues[0]?.path ?? 'Some restore details'}: ${restoreIssues[0]?.reason ?? 'The complete restore detail list is unavailable.'}`,
            },
      )
      void refreshResults(
        false,
        restored.movedCount > 0 && restoreIssueCount === 0,
      )
    } catch (error) {
      setReport((current) =>
        current === null
          ? null
          : {
              ...current,
              restoreState: 'error',
              restoreError:
                error instanceof Error
                  ? `Restore failed: ${error.message}`
                  : 'Restore failed.',
            },
      )
    } finally {
      batchPendingRef.current = false
      setBatchPending(false)
      setBatchOperation(null)
    }
  }, [gateway, refreshResults, refreshState, report])

  const initializationActivity = useMemo(
    () =>
      initializationPending
        ? {
            key: 'initialization',
            label: 'Starting Pangkas Byte',
            detail: 'Checking the local scanner and saved settings.',
          }
        : null,
    [initializationPending],
  )
  const targetPickerActivity = useMemo(
    () =>
      targetPickerPending === null
        ? null
        : {
            key: 'target-picker',
            label:
              targetPickerPending === 'volume'
                ? 'Opening the disk picker'
                : 'Opening the folder picker',
            detail: 'Waiting for the operating system to return a location.',
            currentPath:
              targetPickerPending === 'volume' ? volumeRoot(info) : target,
          },
    [info, target, targetPickerPending],
  )
  const reviewActivity = useMemo(
    () =>
      reviewPending
        ? {
            key: 'review',
            label: 'Preparing cleanup review',
            detail: 'Checking selected roots before any file operation.',
            stats: [
              {
                label: 'Selected roots',
                value: selectionView.summary.selectedCount.toLocaleString(),
              },
              {
                label: 'Estimated cleanup',
                value: formatBytes(selectionView.summary.estimatedCleanupBytes),
              },
            ],
          }
        : null,
    [
      reviewPending,
      selectionView.summary.estimatedCleanupBytes,
      selectionView.summary.selectedCount,
    ],
  )
  const cleanupActivity = useMemo(
    () =>
      !batchPending
        ? null
        : {
            key: 'cleanup',
            label:
              batchOperation === 'retry'
                ? 'Retrying failed cleanup'
                : batchOperation === 'restore'
                  ? 'Restoring the last cleanup'
                  : 'Applying cleanup',
            detail:
              'Waiting for the filesystem result before unlocking the app.',
            stats:
              batchOperation === 'restore'
                ? undefined
                : [
                    {
                      label: 'Items',
                      value: (
                        reviewSummary?.total ??
                        selectionView.summary.selectedCount
                      ).toLocaleString(),
                    },
                    {
                      label: 'Estimated size',
                      value: formatBytes(
                        reviewSummary?.estimatedBytes ??
                          selectionView.summary.estimatedCleanupBytes,
                      ),
                    },
                  ],
          },
    [
      batchOperation,
      batchPending,
      reviewSummary?.estimatedBytes,
      reviewSummary?.total,
      selectionView.summary.estimatedCleanupBytes,
      selectionView.summary.selectedCount,
    ],
  )
  const refreshActivity = useMemo(
    () =>
      refreshState === 'pending'
        ? refreshMode === 'incremental'
          ? {
              key: 'refresh',
              label: 'Updating scan results',
              detail: 'Refreshing changed folders after cleanup.',
              currentPath: progress.currentDir,
            }
          : {
              key: 'refresh',
              label: 'Refreshing scan results',
              detail:
                progress.phase === 'walking'
                  ? 'Rechecking the full target after the cleanup.'
                  : 'Indexing refreshed results for Explorer.',
              stats: [
                {
                  label: 'Entries seen',
                  value: progress.entriesSeen.toLocaleString(),
                },
                {
                  label: 'Counted so far',
                  value: formatBytes(progress.bytesSeen),
                },
              ],
              currentPath: progress.currentDir,
            }
        : null,
    [
      progress.bytesSeen,
      progress.currentDir,
      progress.entriesSeen,
      progress.phase,
      refreshMode,
      refreshState,
    ],
  )

  // Settings persistence runs asynchronously with inline status feedback rather
  // than locking the whole window behind a modal loader.
  useAppBlockingActivity(initializationActivity)
  useAppBlockingActivity(targetPickerActivity)
  useAppBlockingActivity(reviewActivity)
  useAppBlockingActivity(cleanupActivity)
  useAppBlockingActivity(refreshActivity)

  return (
    <main className="pb-page" data-testid="scan-workspace" tabIndex={-1}>
      <h1 className="pb-visually-hidden">Pangkas Byte storage scanner</h1>

      {phase === 'pick' && gateway !== null && (
        <PickScreen
          isDesktop={gateway.kind === 'desktop'}
          sandboxed={info?.sandboxed === true}
          homeNeedsGrant={
            info?.sandboxed === true &&
            !hasSandboxGrant(info.homePath, info.grantedRoots ?? [])
          }
          selected={selectedTarget}
          onSelect={setSelectedTarget}
          target={target}
          displayTarget={activeTargetPath(selectedTarget, target, info)}
          homePath={info?.homePath ?? target}
          pickerPending={targetPickerPending}
          onPickTarget={(kind) => void chooseTarget(kind)}
          onStart={startScan}
          settings={settings}
          settingsStatus={settingsStatus}
          settingsError={settingsError}
          onApplyPreset={applyPreset}
          onAdvancedChange={updateAdvanced}
        />
      )}

      {phase === 'scanning' && (
        <ScanningScreen
          progress={progress}
          cancelRequested={cancelRequested}
          error={scanError}
          onCancel={() => void cancelScan()}
        />
      )}

      {phase === 'error' && (
        <ScanErrorScreen
          message={scanError ?? 'The desktop scan failed.'}
          onRetry={gateway === null ? undefined : startScan}
          onBack={returnToStart}
        />
      )}

      {phase === 'results' &&
        resultSummary !== null &&
        resultMetadata !== null &&
        treemap !== null && (
          <ResultsScreen
            summary={resultSummary}
            sandboxed={info?.sandboxed === true}
            filter={filter}
            onFilter={changeFilter}
            explorerView={explorerView}
            onExplorerView={changeExplorerView}
            treeWindow={treeWindow}
            treeWindowCache={treeWindowCacheRef.current}
            treeCacheIdentity={currentTreeCacheIdentity}
            treeCacheVersion={treeCacheVersion}
            treePending={treePending}
            treeError={treeError}
            listPage={listPage}
            listPageCache={listPageCacheRef.current}
            listCacheIdentity={currentListCacheIdentity}
            listCacheVersion={listCacheVersion}
            listPending={listPending}
            listError={listError}
            focusReveal={treeRevealFocus}
            revealPath={treeRevealPath}
            onRevealComplete={completeTreeReveal}
            onLoadTreePage={loadCurrentTreePage}
            onLoadListPage={loadCurrentListPage}
            onRetryTree={retryTree}
            onRetryList={retryList}
            onToggleExpanded={toggleTreeExpanded}
            onRevealPath={(path) => {
              setTreeRevealFocus(true)
              setTreeRevealPath(path)
            }}
            onShowInTree={showInTree}
            onPrewarmFolder={prewarmFolder}
            selection={selection}
            selectionView={selectionView}
            selectionStatusByPath={selectionStatusByPath}
            selectionPending={selectionPending}
            onToggle={toggleSelection}
            onSelectCurrentWindow={selectCurrentWindow}
            onSelectAllMatching={selectAllMatching}
            onToggleMatchingFilter={toggleMatchingFilter}
            onSelectSafeToClean={selectSafeToClean}
            onClearSelection={clearSelection}
            onDeselectParent={deselectParent}
            reviewPending={reviewPending}
            selectionNotice={selectionNotice}
            metadata={resultMetadata}
            cleanupAuthorized={resultMetadata.scanId !== null}
            onOpenReview={() => void openReview()}
            reviewError={reviewLoadError}
            onRetryReview={retryReview}
            gaps={gaps}
            gapTotal={gapTotal}
            treemap={treemap}
            treemapDetail={treemapDetail}
            treemapPending={treemapPending}
            onTreemapNavigate={(path, focusExplorer = true) => {
              if (focusExplorer) setExplorerView('tree')
              setTreeRevealFocus(focusExplorer)
              setTreeRevealPath(path)
              void loadTreemap(path, treemapDetail)
            }}
            onTreemapDetail={(detail) =>
              void loadTreemap(treemap.rootPath, detail)
            }
            receipt={receipt}
            receiptPending={receiptPending}
            error={scanError}
            onDismissError={() => setScanError(null)}
            onOpenReceipt={(path) => void openReceipt(path)}
            onCloseReceipt={closeReceipt}
            onCleanReviewItem={(item) => void cleanReviewItem(item)}
            cleanupPending={batchPending}
            onScanAgain={startScan}
            onBackToStart={returnToStart}
          />
        )}

      {phase === 'review' && (
        <ReviewScreen
          items={reviewItems}
          reviewCache={reviewChunkCacheRef.current}
          summary={reviewSummary}
          offset={reviewOffset}
          isDesktop={gateway?.kind === 'desktop'}
          permanentConfirmed={permanentConfirmed}
          pending={batchPending}
          error={batchError}
          onPermanentToggle={setPermanentConfirmed}
          onConfirm={(mode) => void runBatch(mode)}
          onLoadOffset={(offset) => {
            if (reviewSelection !== null) {
              return loadReviewChunk(reviewSelection, offset, false)
            }
            return Promise.resolve(null)
          }}
          reviewError={reviewLoadError}
          reviewPending={reviewPending}
          onRetryReview={retryReview}
          onBack={() => setPhase('results')}
        />
      )}

      {phase === 'report' && report !== null && (
        <ReportScreen
          report={report}
          pending={batchPending}
          onRestore={() => void restoreLast()}
          onRetryFailed={() => void runBatch(report.mode, undefined, true)}
          refreshState={refreshState}
          refreshMode={refreshMode}
          refreshError={refreshError}
          onRetryRefresh={() => void refreshResults()}
          onViewResults={() => setPhase('results')}
          onScanAgain={startScan}
          onBackToStart={returnToStart}
        />
      )}
    </main>
  )
}
