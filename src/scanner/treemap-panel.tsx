import { useEffect, useMemo, useRef, useState } from 'react'
import { ChartDonut, SquaresFour } from '@phosphor-icons/react'
import {
  focusVisibleDestination,
  isFocusableRestoreTarget,
} from '../app-blocking-loader'
import type {
  HierarchicalTreemapCell,
  HierarchicalTreemapView,
  TreemapDetail,
} from '../domain/hierarchical-treemap'
import { TREEMAP_FOLDER_HEADER_HEIGHT } from '../domain/hierarchical-treemap'
import type { ResultSelectionView } from '../domain/result-model'
import {
  baobabItemColor,
  buildBaobabRingsLayout,
  type DirectoryChartMode,
} from './baobab-chart'
import { formatBytes } from './format-bytes'
import { LoadingSpinner } from './scanner-shared'

function cellAriaLabel(cell: HierarchicalTreemapCell): string {
  const parts = [
    cell.kind === 'aggregate' ? cell.name : cell.path,
    formatBytes(cell.logicalBytes),
  ]
  if (cell.verdict === 'safe') parts.push('safe to clean')
  else if (cell.verdict === 'review') parts.push('review first')
  if (cell.kind === 'dir' && cell.hasChildren) {
    parts.push('open this folder')
  } else if (cell.kind === 'file') {
    parts.push('open receipt')
  }
  return parts.join(', ')
}

export function TreeSizeTreemap(props: {
  view: HierarchicalTreemapView
  detail: TreemapDetail
  pending: boolean
  focusExplorer: boolean
  onNavigate: (path: string, focusExplorer?: boolean) => void
  onDetail: (detail: TreemapDetail) => void
  selectionView: ResultSelectionView
  onOpenReceipt: (path: string) => void
}) {
  const [chartMode, setChartMode] = useState<DirectoryChartMode>('rings')
  const [hoveredPath, setHoveredPath] = useState<string | null>(null)
  const parent = props.view.ancestors.at(-2)
  const locationRef = useRef<HTMLElement>(null)
  const upButtonRef = useRef<HTMLButtonElement>(null)
  const previousRootRef = useRef(props.view.rootPath)
  const focusAfterNavigationRef = useRef(false)
  // The user's focus intent must survive until the new root arrives; the
  // reveal completion resets the prop that describes it.
  const navigationFocusRef = useRef<boolean | null>(null)
  const statusByPath = useMemo(
    () =>
      new Map(
        props.selectionView.statuses.map((status) => [status.path, status]),
      ),
    [props.selectionView.statuses],
  )
  const ringsLayout = useMemo(
    () => buildBaobabRingsLayout(props.view, props.detail),
    [props.detail, props.view],
  )
  const hoveredRingSector = useMemo(
    () =>
      hoveredPath === null
        ? undefined
        : ringsLayout.sectors.find(
            (sector) => sector.cell.path === hoveredPath,
          ),
    [hoveredPath, ringsLayout.sectors],
  )
  const hoveredCell = useMemo(
    () =>
      hoveredPath === null
        ? undefined
        : props.view.cells.find((cell) => cell.path === hoveredPath),
    [hoveredPath, props.view.cells],
  )

  useEffect(() => {
    setHoveredPath(null)
  }, [props.view.rootPath])

  function navigateTo(path: string, focusExplorer: boolean): void {
    navigationFocusRef.current = focusExplorer
    props.onNavigate(path, focusExplorer)
  }

  useEffect(() => {
    if (previousRootRef.current !== props.view.rootPath) {
      previousRootRef.current = props.view.rootPath
      focusAfterNavigationRef.current = !(
        navigationFocusRef.current ?? props.focusExplorer
      )
      navigationFocusRef.current = null
    }
    if (props.pending || !focusAfterNavigationRef.current) return
    const focusLocation = (): void => {
      if (
        document.querySelector('[data-testid="app-blocking-loader"]') !== null
      ) {
        window.requestAnimationFrame(focusLocation)
        return
      }
      const destination =
        props.view.ancestors.length > 1
          ? upButtonRef.current
          : locationRef.current
      if (isFocusableRestoreTarget(destination)) destination.focus()
      else focusVisibleDestination()
    }
    window.requestAnimationFrame(focusLocation)
    focusAfterNavigationRef.current = false
  }, [
    props.focusExplorer,
    props.pending,
    props.view.ancestors.length,
    props.view.rootPath,
  ])

  function activate(
    cell: HierarchicalTreemapCell,
    focusExplorer: boolean,
  ): void {
    if (cell.kind === 'dir' && cell.hasChildren) {
      navigateTo(cell.path, focusExplorer)
      return
    }
    if (cell.kind === 'file') props.onOpenReceipt(cell.path)
  }

  const centerDiameterPct =
    ((ringsLayout.centerRadius * 2) / ringsLayout.viewBoxSize) * 100
  const activeInspectCell = hoveredRingSector?.cell ?? hoveredCell
  const activeInspectShare =
    activeInspectCell !== undefined && props.view.logicalBytes > 0
      ? (activeInspectCell.logicalBytes / props.view.logicalBytes) * 100
      : null

  return (
    <figure className="pb-treemap" data-testid="results-treemap">
      <div className="pb-treemap-toolbar">
        <div className="pb-treemap-top">
          <div className="pb-treemap-heading">
            <strong>
              {chartMode === 'rings' ? 'Rings Chart' : 'Treemap Chart'}
            </strong>
            <span className="pb-num">
              {formatBytes(props.view.logicalBytes)}
            </span>
            <span className="pb-treemap-selection-hint">
              Select items in Explorer
            </span>
          </div>
          <div className="pb-treemap-controls">
            {parent !== undefined && (
              <button
                ref={upButtonRef}
                type="button"
                className="pb-btn pb-btn--compact"
                disabled={props.pending}
                onClick={(event) => navigateTo(parent.path, event.detail > 0)}
              >
                Up one level
              </button>
            )}
            <label className="pb-select-field" htmlFor="pb-treemap-detail">
              <span>Detail</span>
              <select
                id="pb-treemap-detail"
                value={props.detail}
                disabled={props.pending}
                onChange={(event) => {
                  const detail = event.target.value
                  if (
                    detail === 'low' ||
                    detail === 'medium' ||
                    detail === 'high'
                  ) {
                    props.onDetail(detail)
                  }
                }}
              >
                <option value="low">Low</option>
                <option value="medium">Balanced</option>
                <option value="high">High</option>
              </select>
            </label>
          </div>
        </div>
        <nav
          ref={locationRef}
          className="pb-treemap-breadcrumbs"
          aria-label="Treemap location"
          tabIndex={-1}
        >
          {props.view.ancestors.map((ancestor, index) => {
            const current = index === props.view.ancestors.length - 1
            return (
              <span key={ancestor.path} className="pb-breadcrumb-step">
                {index > 0 && (
                  <span className="pb-breadcrumb-sep" aria-hidden="true">
                    ›
                  </span>
                )}
                <button
                  type="button"
                  disabled={current || props.pending}
                  aria-current={current ? 'location' : undefined}
                  onClick={(event) =>
                    navigateTo(ancestor.path, event.detail > 0)
                  }
                >
                  {ancestor.name}
                </button>
              </span>
            )
          })}
        </nav>
      </div>

      <div
        className={`pb-treemap-canvas ${chartMode === 'rings' ? 'pb-treemap-canvas--rings' : 'pb-treemap-canvas--map'}`}
        aria-busy={props.pending}
        onMouseLeave={() => setHoveredPath(null)}
      >
        {chartMode === 'rings' ? (
          ringsLayout.sectors.length === 0 && !props.pending ? (
            <div className="pb-treemap-empty">
              No sized items in this folder.
            </div>
          ) : (
            <div className="pb-rings-stage" data-testid="baobab-rings-chart">
              <svg
                className="pb-rings-svg"
                viewBox={`0 0 ${ringsLayout.viewBoxSize} ${ringsLayout.viewBoxSize}`}
                aria-hidden="true"
              >
                {ringsLayout.sectors.map((sector) => {
                  const status = statusByPath.get(sector.cell.path)?.state
                  const isSelected =
                    status === 'selected' || status === 'included'
                  const isHovered = hoveredPath === sector.cell.path
                  const isChildOfHovered =
                    hoveredPath !== null &&
                    sector.cell.parentPath === hoveredPath
                  const swatch = baobabItemColor(
                    sector.colorPos,
                    sector.depth,
                    ringsLayout.maxDepth,
                    isHovered || isChildOfHovered,
                  )
                  const interactive =
                    (sector.cell.kind === 'dir' && sector.cell.hasChildren) ||
                    sector.cell.kind === 'file'
                  return (
                    <g key={sector.cell.path}>
                      <path
                        d={sector.pathData}
                        fill={swatch.fill}
                        className={[
                          'pb-rings-arc',
                          interactive ? 'pb-rings-arc--interactive' : undefined,
                          isSelected ? 'pb-rings-arc--selected' : undefined,
                          isHovered ? 'pb-rings-arc--hovered' : undefined,
                        ]
                          .filter((part): part is string => part !== undefined)
                          .join(' ')}
                        onMouseEnter={() => setHoveredPath(sector.cell.path)}
                        onClick={
                          interactive && !props.pending
                            ? () => activate(sector.cell, true)
                            : undefined
                        }
                      />
                      {sector.continued && sector.continuedArcData !== null && (
                        <path
                          d={sector.continuedArcData}
                          className="pb-rings-continued"
                        />
                      )}
                    </g>
                  )
                })}
                <circle
                  cx={ringsLayout.center}
                  cy={ringsLayout.center}
                  r={ringsLayout.centerRadius - 1}
                  className="pb-rings-center-ring"
                />
              </svg>

              <div
                className="pb-rings-center"
                style={{
                  width: `${centerDiameterPct}%`,
                  height: `${centerDiameterPct}%`,
                }}
              >
                {parent !== undefined && hoveredRingSector === undefined ? (
                  <button
                    type="button"
                    className="pb-rings-center-btn"
                    disabled={props.pending}
                    title={`Go up to ${parent.name}`}
                    aria-label={`Go up to ${parent.name}`}
                    onClick={(event) =>
                      navigateTo(parent.path, event.detail > 0)
                    }
                  >
                    <strong className="pb-num">
                      {formatBytes(props.view.logicalBytes)}
                    </strong>
                    <span>{props.view.rootName}</span>
                  </button>
                ) : (
                  <div className="pb-rings-center-readout">
                    <strong className="pb-num">
                      {formatBytes(
                        hoveredRingSector?.cell.logicalBytes ??
                          props.view.logicalBytes,
                      )}
                    </strong>
                    <span>
                      {hoveredRingSector?.cell.name ?? props.view.rootName}
                    </span>
                    {hoveredRingSector !== undefined && (
                      <small className="pb-num">
                        {hoveredRingSector.shareOfRoot.toFixed(1)}%
                      </small>
                    )}
                  </div>
                )}
              </div>

              <div className="pb-rings-pins">
                {ringsLayout.sectors.map((sector) => {
                  const { cell } = sector
                  const interactive =
                    (cell.kind === 'dir' && cell.hasChildren) ||
                    cell.kind === 'file'
                  const status = statusByPath.get(cell.path)?.state
                  const isSelected =
                    status === 'selected' || status === 'included'
                  const title = cellAriaLabel(cell)
                  const pinStyle = {
                    left: `${sector.midPercentX}%`,
                    top: `${sector.midPercentY}%`,
                  }

                  if (!interactive) {
                    if (!isSelected) return null
                    return (
                      <span
                        key={cell.path}
                        className="pb-rings-pin pb-rings-pin--static pb-treemap-cell--selected"
                        style={pinStyle}
                        title={title}
                      >
                        <span className="pb-visually-hidden">{cell.name}</span>
                      </span>
                    )
                  }

                  return (
                    <button
                      key={cell.path}
                      type="button"
                      className={[
                        'pb-rings-pin',
                        isSelected ? 'pb-treemap-cell--selected' : undefined,
                      ]
                        .filter((part): part is string => part !== undefined)
                        .join(' ')}
                      style={pinStyle}
                      disabled={props.pending}
                      title={title}
                      aria-label={title}
                      onMouseEnter={() => setHoveredPath(cell.path)}
                      onFocus={() => setHoveredPath(cell.path)}
                      onBlur={() =>
                        setHoveredPath((current) =>
                          current === cell.path ? null : current,
                        )
                      }
                      onClick={(event) => activate(cell, event.detail > 0)}
                    >
                      <span className="pb-visually-hidden">{cell.name}</span>
                    </button>
                  )
                })}
              </div>
            </div>
          )
        ) : (
          <>
            {props.view.cells.map((cell) => {
              const showName = cell.width >= 60 && cell.height >= 24
              const showSize = cell.width >= 84 && cell.height >= 42
              const status = statusByPath.get(cell.path)?.state
              const isSelected = status === 'selected' || status === 'included'
              const isHovered = hoveredPath === cell.path
              const colorPosition =
                cell.depth % 2 !== 0
                  ? (cell.x / 1000) * 200
                  : (cell.y / 460) * 200
              const swatch = baobabItemColor(
                colorPosition,
                cell.depth,
                ringsLayout.maxDepth,
                isHovered,
              )
              const className = [
                'pb-treemap-cell',
                `pb-treemap-cell--${cell.kind}`,
                `pb-treemap-cell--${cell.verdict}`,
                `pb-treemap-cell--depth-${Math.min(cell.depth, 5)}`,
                isSelected ? 'pb-treemap-cell--selected' : undefined,
              ]
                .filter((part): part is string => part !== undefined)
                .join(' ')
              const title = cellAriaLabel(cell)
              const position = {
                left: `${cell.x / 10}%`,
                top: `${cell.y / 4.6}%`,
                width: `${cell.width / 10}%`,
                height: `${cell.height / 4.6}%`,
                zIndex: cell.depth,
                backgroundColor: swatch.fill,
                color: swatch.ink,
              }

              if (cell.kind === 'dir' && cell.hasChildren) {
                const headerHeight = Math.min(
                  100,
                  (TREEMAP_FOLDER_HEADER_HEIGHT / cell.height) * 100,
                )
                return (
                  <div
                    key={cell.path}
                    className={className}
                    title={title}
                    style={position}
                    onMouseEnter={() => setHoveredPath(cell.path)}
                  >
                    <button
                      type="button"
                      className="pb-treemap-folder-button"
                      disabled={props.pending}
                      aria-label={title}
                      onFocus={() => setHoveredPath(cell.path)}
                      onClick={(event) => activate(cell, event.detail > 0)}
                      style={{ height: `${headerHeight}%`, color: swatch.ink }}
                    >
                      {showName && <b>{cell.name}</b>}
                      {showSize && (
                        <span className="pb-num">
                          {formatBytes(cell.logicalBytes)}
                        </span>
                      )}
                    </button>
                  </div>
                )
              }

              if (cell.kind !== 'file') {
                return (
                  <div
                    key={cell.path}
                    className={className}
                    title={title}
                    style={position}
                    onMouseEnter={() => setHoveredPath(cell.path)}
                  >
                    {showName && <b>{cell.name}</b>}
                    {showSize && (
                      <span className="pb-num">
                        {formatBytes(cell.logicalBytes)}
                      </span>
                    )}
                  </div>
                )
              }

              return (
                <div
                  key={cell.path}
                  className={className}
                  title={title}
                  style={position}
                  onMouseEnter={() => setHoveredPath(cell.path)}
                >
                  <button
                    type="button"
                    className="pb-treemap-cell-main"
                    disabled={props.pending}
                    title={title}
                    aria-label={title}
                    style={{ color: swatch.ink }}
                    onFocus={() => setHoveredPath(cell.path)}
                    onClick={(event) => activate(cell, event.detail > 0)}
                  >
                    {showName && <b>{cell.name}</b>}
                    {showSize && (
                      <span className="pb-num">
                        {formatBytes(cell.logicalBytes)}
                      </span>
                    )}
                  </button>
                </div>
              )
            })}
            {props.view.cells.length === 0 && !props.pending && (
              <div className="pb-treemap-empty">
                No sized items in this folder.
              </div>
            )}
          </>
        )}

        {props.pending && (
          <div className="pb-treemap-loading" role="status">
            <LoadingSpinner size="sm" />
            <span>Updating directory map…</span>
          </div>
        )}
      </div>

      <figcaption className="pb-treemap-caption">
        <span className="pb-treemap-status pb-num">
          {activeInspectCell !== undefined ? (
            <>
              <strong>{activeInspectCell.name}</strong> ·{' '}
              {formatBytes(activeInspectCell.logicalBytes)}
              {activeInspectShare !== null
                ? ` (${activeInspectShare.toFixed(1)}%)`
                : ''}
              {activeInspectCell.verdict === 'safe'
                ? ' · Safe to clean'
                : activeInspectCell.verdict === 'review'
                  ? ' · Review first'
                  : ''}
            </>
          ) : (
            <>
              {props.view.rootName} ·{' '}
              {(chartMode === 'rings'
                ? ringsLayout.sectors.length
                : props.view.cells.length
              ).toLocaleString()}{' '}
              visible
              {props.view.hiddenItems > 0
                ? ` · ${props.view.hiddenItems.toLocaleString()} below threshold`
                : ''}
            </>
          )}
        </span>
        <div
          className="pb-chart-switcher"
          role="group"
          aria-label="Chart visualization mode"
        >
          <button
            type="button"
            className="pb-chart-switch-btn"
            data-active={chartMode === 'rings'}
            aria-pressed={chartMode === 'rings'}
            onClick={() => setChartMode('rings')}
          >
            <ChartDonut aria-hidden="true" />
            <span>Rings</span>
          </button>
          <button
            type="button"
            className="pb-chart-switch-btn"
            data-active={chartMode === 'treemap'}
            aria-pressed={chartMode === 'treemap'}
            onClick={() => setChartMode('treemap')}
          >
            <SquaresFour aria-hidden="true" />
            <span>Treemap</span>
          </button>
        </div>
      </figcaption>
    </figure>
  )
}
