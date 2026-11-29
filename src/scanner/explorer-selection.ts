import type {
  ResultSelection,
  ResultSelectionStatusState,
  ResultSelectionView,
  ResultTreeSelectionState,
  ResultTreeSelectionView,
} from '../domain/result-model'

/** Authoritative empty selection view: no cleanup roots and no statuses. */
export function emptyResultSelectionView(): ResultSelectionView {
  return {
    summary: { selectedCount: 0, estimatedCleanupBytes: 0, folderCount: 0 },
    statuses: [],
  }
}

export function isEmptyResultSelection(selection: ResultSelection): boolean {
  return (
    selection.matchingFilters.length === 0 &&
    selection.includedPaths.length === 0
  )
}

/**
 * Map one authoritative tree selection state into the legacy result shape.
 * `mixed` is a tree-only state: the path is either a partial selection root or
 * an ancestor that only contains selected items. Neither case means the path
 * itself is selected, so it maps to `unselected`, which is what the legacy
 * selected/included/unselected contract reports for the scan root, context
 * ancestors, and ineligible paths.
 */
export function legacySelectionStatus(
  state: ResultTreeSelectionState,
): ResultSelectionStatusState {
  return state === 'mixed' ? 'unselected' : state
}

export function legacySelectionViewFromTree(
  view: ResultTreeSelectionView,
): ResultSelectionView {
  return {
    summary: view.summary,
    statuses: view.statuses.map((status) => ({
      ...status,
      state: legacySelectionStatus(status.state),
    })),
  }
}

/** The tree cache selection surface the Explorer UI depends on. */
export interface ExplorerSelectionSource {
  treeSelection(
    selection: ResultSelection,
    paths: ReadonlyArray<string>,
  ): Promise<ResultTreeSelectionView>
}

/** Authoritative empty tree selection view: no cleanup roots and no statuses. */
export function emptyResultTreeSelectionView(): ResultTreeSelectionView {
  return {
    summary: { selectedCount: 0, estimatedCleanupBytes: 0, folderCount: 0 },
    statuses: [],
  }
}

/**
 * Load the full tree selection view (including `mixed` parent states) through
 * the cached tree selection source.
 */
export function loadExplorerTreeSelectionView(
  source: ExplorerSelectionSource,
  selection: ResultSelection,
  paths: ReadonlyArray<string>,
): Promise<ResultTreeSelectionView> {
  if (isEmptyResultSelection(selection)) {
    return Promise.resolve(emptyResultTreeSelectionView())
  }
  return source.treeSelection(selection, paths)
}

/**
 * Load the Explorer selection view through the cached tree selection source.
 * An empty selection is authoritative without a read: it has no roots and no
 * selected paths. Every other selection keeps the source's error contract.
 */
export function loadExplorerSelectionView(
  source: ExplorerSelectionSource,
  selection: ResultSelection,
  paths: ReadonlyArray<string>,
): Promise<ResultSelectionView> {
  if (isEmptyResultSelection(selection)) {
    return Promise.resolve(emptyResultSelectionView())
  }
  return loadExplorerTreeSelectionView(source, selection, paths).then((view) =>
    legacySelectionViewFromTree(view),
  )
}
