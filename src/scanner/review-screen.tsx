import { useEffect, useMemo, useRef, useState } from 'react'
import {
  CLEANUP_REVIEW_BATCH_SIZE,
  type CleanupReviewBatch,
  type CleanupReviewItem,
} from '../domain/result-model'
import { formatBytes } from './format-bytes'
import { VerdictBadge, type ReviewSummary } from './scanner-shared'
import {
  REVIEW_ROW_HEIGHT,
  VIRTUAL_OVERSCAN,
  getBoundedScrollEdgePosition,
  getBoundedScrollWindow,
  getVirtualRange,
  rebaseBoundedScrollPosition,
} from './virtual-window'

export function ReviewScreen(props: {
  items: CleanupReviewItem[]
  reviewCache: ReadonlyMap<string, CleanupReviewBatch>
  summary: ReviewSummary | null
  offset: number
  isDesktop: boolean
  permanentConfirmed: boolean
  pending: boolean
  error: string | null
  reviewError: string | null
  reviewPending: boolean
  onPermanentToggle: (checked: boolean) => void
  onConfirm: (mode: 'trash' | 'permanent') => void
  onLoadOffset: (offset: number) => Promise<CleanupReviewBatch | null>
  onRetryReview: () => void
  onBack: () => void
}) {
  const reviewScrollRef = useRef<HTMLDivElement>(null)
  const [reviewScrollTop, setReviewScrollTop] = useState(0)
  const [reviewViewportHeight, setReviewViewportHeight] = useState(0)
  const [reviewWindowStart, setReviewWindowStart] = useState(0)
  const reviewWindowStartRef = useRef(0)
  const reviewRequestRef = useRef<number | null>(null)
  const reviewRequestSequenceRef = useRef(0)

  const byCategory = useMemo(() => {
    if (
      props.summary?.categories !== undefined &&
      props.summary.categories.length > 0
    ) {
      return props.summary.categories.map((group) => ({
        label: group.label,
        isCategorized: group.isCategorized,
        verdict: group.verdict,
        count: group.count,
        bytes: group.estimatedBytes,
      }))
    }
    const groups = new Map<
      string,
      {
        label: string
        isCategorized: boolean
        verdict: 'safe' | 'review'
        count: number
        bytes: number
      }
    >()
    for (const item of props.items) {
      const isCategorized = item.categoryLabel !== null
      const label = item.categoryLabel ?? 'Uncategorized'
      const verdict = item.receipt.verdict
      const key = `${verdict}\u0000${isCategorized ? '1' : '0'}\u0000${label}`
      const current = groups.get(key) ?? {
        label,
        isCategorized,
        verdict,
        count: 0,
        bytes: 0,
      }
      current.count += 1
      current.bytes += item.estimatedCleanupBytes
      groups.set(key, current)
    }
    return [...groups.values()]
  }, [props.items, props.summary?.categories])

  const hasReviewItems =
    props.summary?.hasReviewItems ??
    props.items.some((item) => item.receipt.verdict === 'review')
  const permanentAllowed =
    props.summary?.permanentAllowed ??
    (props.items.length > 0 &&
      !hasReviewItems &&
      props.items.every(
        (item) =>
          item.receipt.verdict === 'safe' &&
          item.receipt.category?.rating === 'safe',
      ))

  const totalBytes =
    props.summary?.estimatedBytes ??
    props.items.reduce((sum, item) => sum + item.estimatedCleanupBytes, 0)
  const totalItems = props.summary?.total ?? props.items.length
  const itemLabel = `${totalItems} item${totalItems === 1 ? '' : 's'}`
  const reviewWindow = getBoundedScrollWindow(totalItems, REVIEW_ROW_HEIGHT)
  const effectiveReviewWindowStart = Math.min(
    reviewWindowStart,
    Math.max(0, totalItems - reviewWindow.physicalRows),
  )
  const reviewRange = getVirtualRange(
    reviewWindow.physicalRows,
    reviewScrollTop,
    reviewViewportHeight,
    REVIEW_ROW_HEIGHT,
    VIRTUAL_OVERSCAN,
  )
  const visibleRange = getVirtualRange(
    reviewWindow.physicalRows,
    reviewScrollTop,
    reviewViewportHeight,
    REVIEW_ROW_HEIGHT,
    0,
  )
  const visibleFrom =
    totalItems === 0 ? 0 : effectiveReviewWindowStart + visibleRange.start + 1
  const visibleTo = effectiveReviewWindowStart + visibleRange.end

  function reviewItemAt(index: number): CleanupReviewItem | undefined {
    const chunkOffset =
      Math.floor(index / CLEANUP_REVIEW_BATCH_SIZE) * CLEANUP_REVIEW_BATCH_SIZE
    const chunk = props.reviewCache.get(`${chunkOffset}`)
    return chunk?.items[index - chunkOffset]
  }

  function requestReviewChunkForScroll(
    scrollTop: number,
    windowStart = reviewWindowStartRef.current,
  ): void {
    if (totalItems === 0) return
    const firstRow =
      windowStart + Math.floor(Math.max(0, scrollTop) / REVIEW_ROW_HEIGHT)
    const requestedOffset =
      Math.floor(firstRow / CLEANUP_REVIEW_BATCH_SIZE) *
      CLEANUP_REVIEW_BATCH_SIZE
    if (
      requestedOffset === props.offset ||
      props.reviewPending ||
      props.pending ||
      reviewRequestRef.current === requestedOffset
    ) {
      return
    }
    const requestSequence = ++reviewRequestSequenceRef.current
    reviewRequestRef.current = requestedOffset
    void props.onLoadOffset(requestedOffset).then(() => {
      if (requestSequence !== reviewRequestSequenceRef.current) return
      reviewRequestRef.current = requestedOffset
    })
  }

  function applyReviewPosition(
    element: HTMLDivElement,
    edge: 'start' | 'end',
  ): void {
    const viewportHeight = element.clientHeight
    const position = getBoundedScrollEdgePosition(
      totalItems,
      REVIEW_ROW_HEIGHT,
      viewportHeight,
      edge,
    )
    reviewWindowStartRef.current = position.logicalStart
    setReviewWindowStart(position.logicalStart)
    element.scrollTop = position.scrollTop
    setReviewScrollTop(position.scrollTop)
    requestReviewChunkForScroll(position.scrollTop, position.logicalStart)
  }

  function handleReviewScroll(element: HTMLDivElement): void {
    const viewportHeight = element.clientHeight
    const position = rebaseBoundedScrollPosition(
      totalItems,
      REVIEW_ROW_HEIGHT,
      reviewWindowStartRef.current,
      element.scrollTop,
      viewportHeight,
    )
    if (position.logicalStart !== reviewWindowStartRef.current) {
      reviewWindowStartRef.current = position.logicalStart
      setReviewWindowStart(position.logicalStart)
    }
    if (element.scrollTop !== position.scrollTop) {
      element.scrollTop = position.scrollTop
    }
    setReviewScrollTop(position.scrollTop)
    setReviewViewportHeight(element.clientHeight)
    requestReviewChunkForScroll(position.scrollTop, position.logicalStart)
  }

  useEffect(() => {
    const element = reviewScrollRef.current
    if (element === null) return
    const updateMetrics = (): void => {
      setReviewScrollTop(element.scrollTop)
      setReviewViewportHeight(element.clientHeight)
    }
    updateMetrics()
    if (!('ResizeObserver' in globalThis)) return
    const observer = new globalThis.ResizeObserver(updateMetrics)
    observer.observe(element)
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    reviewRequestRef.current = null
  }, [props.offset])

  useEffect(() => {
    if (props.reviewPending || props.pending) return
    requestReviewChunkForScroll(reviewScrollTop, reviewWindowStart)
  }, [
    props.offset,
    props.pending,
    props.reviewPending,
    reviewScrollTop,
    reviewWindowStart,
  ])

  return (
    <section
      className="pb-workspace pb-workspace--centered"
      aria-label="Review cleanup batch"
    >
      <div className="pb-screen-scroll">
        <div className="pb-sheet">
          <div className="pb-sheet-header">
            <div>
              <h2 className="pb-sheet-title">Clean {itemLabel}</h2>
              <p className="pb-sheet-subtitle pb-num" data-testid="review-cost">
                ≈ {formatBytes(totalBytes)} estimated cleanup · everything goes
                to Trash first
              </p>
            </div>
          </div>

          {props.error !== null && (
            <div className="pb-inline-error" role="alert">
              {props.error}
            </div>
          )}
          {props.reviewError !== null && (
            <div
              className="pb-inline-error"
              data-testid="review-load-error"
              role="alert"
            >
              <span>{props.reviewError}</span>
              <button
                type="button"
                className="pb-btn pb-btn--compact"
                disabled={props.reviewPending}
                onClick={props.onRetryReview}
              >
                {props.reviewPending ? 'Retrying review…' : 'Retry review'}
              </button>
            </div>
          )}
          {props.summary !== null && props.summary.total > 0 && (
            <div className="pb-selection-notice pb-num" role="status">
              Showing review items {visibleFrom.toLocaleString()}–
              {visibleTo.toLocaleString()} of{' '}
              {props.summary.total.toLocaleString()}. Cleanup runs in batches of{' '}
              {CLEANUP_REVIEW_BATCH_SIZE.toLocaleString()} items, so every
              selected item is checked before cleanup.
            </div>
          )}
          {hasReviewItems && (
            <div className="pb-coverage-warning" role="status">
              <strong>Review-first items are included.</strong>
              <span>
                They can only move to Trash. Permanent deletion is unavailable
                for this batch.
              </span>
            </div>
          )}
          {props.isDesktop && !hasReviewItems && !permanentAllowed && (
            <div
              className="pb-coverage-warning"
              data-testid="permanent-disabled-notice"
              role="status"
            >
              <strong>Heuristic matches move to Trash only.</strong>
              <span>
                Permanent deletion is limited to named Safe to clean categories.
              </span>
            </div>
          )}

          <p className="pb-review-disclaimer" data-testid="review-disclaimer">
            <strong>Recommendations are rule-based, not guarantees.</strong>{' '}
            Verify every listed path before confirming cleanup, especially
            before using permanent deletion.
          </p>

          {byCategory.length > 0 && (
            <div className="pb-review-groups">
              {byCategory.map((group) => (
                <div
                  key={`${group.verdict}:${group.isCategorized ? '1' : '0'}:${group.label}`}
                  className="pb-review-group-row"
                >
                  <VerdictBadge verdict={group.verdict} />
                  <span className="pb-review-group-copy">
                    <strong>{group.label}</strong>
                    <span className="pb-reason">
                      {group.verdict === 'safe'
                        ? group.isCategorized
                          ? 'Typically rebuilds when needed; verify paths before cleaning'
                          : 'Matched temp or cache heuristics; verify paths before cleaning'
                        : 'Needs your review before moving to Trash'}
                    </span>
                  </span>
                  <span className="pb-num pb-review-group-size">
                    {formatBytes(group.bytes)} · {group.count} item
                    {group.count === 1 ? '' : 's'}
                  </span>
                </div>
              ))}
            </div>
          )}

          {totalItems > 0 && (
            <div
              className="pb-review-items-scroll"
              data-testid="review-items-scroll"
              ref={reviewScrollRef}
              tabIndex={0}
              onKeyDown={(event) => {
                if (event.key !== 'Home' && event.key !== 'End') return
                event.preventDefault()
                applyReviewPosition(
                  event.currentTarget,
                  event.key === 'Home' ? 'start' : 'end',
                )
              }}
              onScroll={(event) => {
                handleReviewScroll(event.currentTarget)
              }}
              role="list"
              aria-label="Cleanup review items"
            >
              <div className="pb-review-items-track">
                {reviewRange.offsetTop > 0 && (
                  <div
                    aria-hidden="true"
                    className="pb-virtual-spacer"
                    style={{ height: reviewRange.offsetTop }}
                  />
                )}
                {Array.from(
                  { length: reviewRange.end - reviewRange.start },
                  (_, rowOffset) => {
                    const rowIndex =
                      effectiveReviewWindowStart + reviewRange.start + rowOffset
                    const item = reviewItemAt(rowIndex)
                    if (item === undefined) {
                      return (
                        <div
                          key={`review-placeholder-${rowIndex}`}
                          className="pb-review-item-placeholder"
                          aria-hidden="true"
                          style={{ height: REVIEW_ROW_HEIGHT }}
                        />
                      )
                    }
                    return (
                      <div
                        key={item.path}
                        className="pb-review-item"
                        data-testid="review-item"
                        role="listitem"
                        aria-posinset={rowIndex + 1}
                        aria-setsize={totalItems}
                        aria-label={`${item.name}. Full path: ${item.path}. ${item.receipt.verdict === 'safe' ? 'Safe to clean.' : 'Review first.'} ${item.categoryLabel ?? 'Uncategorized'}. Estimated cleanup ${formatBytes(item.estimatedCleanupBytes)}.`}
                        style={{ height: REVIEW_ROW_HEIGHT }}
                      >
                        <VerdictBadge verdict={item.receipt.verdict} />
                        <span className="pb-review-item-copy">
                          <strong title={item.name}>{item.name}</strong>
                          <span className="pb-full-path" title={item.path}>
                            {item.path}
                          </span>
                          <span className="pb-reason">
                            {item.categoryLabel ?? 'Uncategorized'}
                          </span>
                        </span>
                        <span className="pb-num">
                          {formatBytes(item.estimatedCleanupBytes)}
                        </span>
                      </div>
                    )
                  },
                )}
                {reviewRange.offsetBottom > 0 && (
                  <div
                    aria-hidden="true"
                    className="pb-virtual-spacer"
                    style={{ height: reviewRange.offsetBottom }}
                  />
                )}
              </div>
            </div>
          )}

          {props.isDesktop && permanentAllowed && (
            <label className="pb-permanent-row">
              <input
                type="checkbox"
                checked={props.permanentConfirmed}
                disabled={props.pending}
                onChange={(event) =>
                  props.onPermanentToggle(event.target.checked)
                }
              />
              <span>
                Delete permanently instead of moving to Trash{' '}
                <span className="pb-permanent-warn">
                  (irreversible; Restore will not be possible)
                </span>
              </span>
            </label>
          )}
        </div>
      </div>

      <footer className="pb-cta-footer" data-testid="review-cta-footer">
        <button
          type="button"
          className="pb-btn"
          disabled={props.pending}
          onClick={props.onBack}
        >
          Go back
        </button>
        {props.permanentConfirmed && permanentAllowed ? (
          <button
            type="button"
            className="pb-btn pb-btn--danger"
            disabled={props.pending}
            onClick={() => props.onConfirm('permanent')}
          >
            {props.pending ? 'Deleting…' : `Permanently delete ${itemLabel}`}
          </button>
        ) : (
          <button
            type="button"
            className="pb-btn pb-btn--primary"
            disabled={props.pending}
            onClick={() => props.onConfirm('trash')}
          >
            {props.pending ? 'Moving to Trash…' : `Move ${itemLabel} to Trash`}
          </button>
        )}
      </footer>
    </section>
  )
}
