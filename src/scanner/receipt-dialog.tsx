import { useEffect, useRef, useState } from 'react'
import {
  focusVisibleDestination,
  isFocusableRestoreTarget,
} from '../app-blocking-loader'
import type { TriageItem } from '../domain/gateway'
import { VerdictBadge } from './scanner-shared'

function pointerOutsideDialog(
  event: PointerEvent,
  dialog: HTMLDialogElement,
): boolean {
  const rect = dialog.getBoundingClientRect()
  return (
    event.clientX < rect.left ||
    event.clientX > rect.right ||
    event.clientY < rect.top ||
    event.clientY > rect.bottom
  )
}

function humanSummary(item: TriageItem): string {
  const { verdict, category } = item.receipt
  if (verdict === 'safe') {
    if (category !== undefined) {
      return `${category.label} typically rebuilds automatically when needed. Verify the path before cleaning.`
    }
    return 'Matched temp or cache heuristics, not a named cache category. Inspect the path before cleaning.'
  }
  if (category !== undefined) {
    return `${category.label}: deleting it has a real cost, so inspect it before removing.`
  }
  if (item.receipt.flags.large || item.receipt.flags.stale) {
    return 'This item is large or untouched for a long time. Decide whether you still need it.'
  }
  return 'No rule matched this file. Decide whether you still need it.'
}

export function ReceiptDrawer({
  item,
  onClose,
  onCleanReviewItem,
  cleanupPending,
  cleanupAuthorized,
}: {
  item: TriageItem
  onClose: () => void
  onCleanReviewItem: (item: TriageItem) => void
  cleanupPending: boolean
  cleanupAuthorized: boolean
}) {
  const [confirmReviewCleanup, setConfirmReviewCleanup] = useState(false)
  const itemCleanupAuthorized = cleanupAuthorized && item.deletionAuthorized
  const dialogRef = useRef<HTMLDialogElement>(null)
  const closeButtonRef = useRef<HTMLButtonElement>(null)
  const closedRef = useRef(false)

  useEffect(() => {
    setConfirmReviewCleanup(false)
  }, [item.path])

  useEffect(() => {
    const dialog = dialogRef.current
    if (dialog === null) return
    closedRef.current = false
    if (!dialog.open) {
      if ('showModal' in dialog && dialog.showModal !== undefined) {
        dialog.showModal()
      } else {
        dialog.setAttribute('open', '')
      }
    }

    let cancelled = false
    const focusCloseButton = (): void => {
      if (cancelled) return
      if (
        document.querySelector('[data-testid="app-blocking-loader"]') !== null
      ) {
        window.requestAnimationFrame(focusCloseButton)
        return
      }
      if (isFocusableRestoreTarget(closeButtonRef.current)) {
        closeButtonRef.current.focus()
      } else {
        focusVisibleDestination()
      }
    }
    window.requestAnimationFrame(focusCloseButton)

    // Progressive fallback for browsers without native <dialog closedby="any">
    // (for example WebKit/Safari). Require both pointerdown and pointerup
    // outside the dialog box so text-selection drags never dismiss it.
    let cleanupFallback: (() => void) | undefined
    if (
      'HTMLDialogElement' in globalThis &&
      !('closedBy' in HTMLDialogElement.prototype)
    ) {
      let pressedOutside = false
      const onPointerDown = (event: PointerEvent): void => {
        pressedOutside = pointerOutsideDialog(event, dialog)
      }
      const onPointerUp = (event: PointerEvent): void => {
        if (pressedOutside && pointerOutsideDialog(event, dialog)) {
          dialog.close()
        }
        pressedOutside = false
      }
      dialog.addEventListener('pointerdown', onPointerDown)
      dialog.addEventListener('pointerup', onPointerUp)
      cleanupFallback = () => {
        dialog.removeEventListener('pointerdown', onPointerDown)
        dialog.removeEventListener('pointerup', onPointerUp)
      }
    }

    return () => {
      cancelled = true
      cleanupFallback?.()
      if (dialog.open) {
        closedRef.current = true
        if ('close' in dialog && dialog.close !== undefined) {
          dialog.close()
        } else {
          dialog.removeAttribute('open')
        }
      }
    }
  }, [])

  function notifyClosed(): void {
    if (closedRef.current) return
    closedRef.current = true
    onClose()
  }

  function handleDismiss(): void {
    const dialog = dialogRef.current
    if (
      dialog !== null &&
      dialog.open &&
      'close' in dialog &&
      dialog.close !== undefined
    ) {
      dialog.close()
      return
    }
    notifyClosed()
  }

  return (
    <dialog
      ref={dialogRef}
      className="pb-receipt-dialog"
      closedby="any"
      aria-labelledby="receipt-title"
      aria-describedby="receipt-summary"
      data-testid="receipt-drawer"
      onClose={notifyClosed}
    >
      <div className="pb-receipt-header">
        <div className="pb-receipt-heading">
          <h1 id="receipt-title">Item receipt</h1>
          <p className="pb-receipt-path">{item.path}</p>
        </div>
        <button
          ref={closeButtonRef}
          type="button"
          className="pb-btn pb-btn--compact"
          autoFocus
          onClick={handleDismiss}
          aria-label="Close receipt"
        >
          Close
        </button>
      </div>

      <div className="pb-receipt-body">
        <div className="pb-receipt-badges">
          <VerdictBadge verdict={item.receipt.verdict} />
          {item.receipt.flags.large && (
            <span className="pb-badge pb-badge--flag">Large</span>
          )}
          {item.receipt.flags.stale && (
            <span className="pb-badge pb-badge--flag">Stale</span>
          )}
        </div>

        <p id="receipt-summary" className="pb-receipt-summary">
          {humanSummary(item)}
        </p>
        <p className="pb-receipt-cost">
          <strong>Deletion cost:</strong>{' '}
          {item.costLine ??
            'No category-specific cost is available. Decide whether this item is replaceable.'}
        </p>
        <p className="pb-receipt-disclaimer" data-testid="receipt-disclaimer">
          Safe to clean is a rule-based recommendation, not a guarantee. Always
          verify the path before confirming cleanup.
        </p>

        {item.vetoes.length > 0 && (
          <div className="pb-permanent-warn">
            Held back: {item.vetoes.join('; ')}
          </div>
        )}

        {!item.deletionAuthorized && (
          <div className="pb-permanent-warn">
            {item.vetoes.length > 0
              ? 'Cleanup is blocked because this path is protected.'
              : 'Cleanup is unavailable because the latest scan did not authorize this path.'}
          </div>
        )}

        <details className="pb-receipt-breakdown">
          <summary>Why this verdict? Full receipt</summary>
          <dl className="pb-receipt-details">
            <dt>Score</dt>
            <dd className="pb-num">
              {item.receipt.score} / promotion threshold
            </dd>
            {item.receipt.signals.map((signal) => (
              <div key={signal.id} className="pb-receipt-signal-row">
                <dt>{signal.label}</dt>
                <dd className="pb-num">
                  {signal.points >= 0 ? '+' : ''}
                  {signal.points} pts · {signal.detail}
                </dd>
              </div>
            ))}
          </dl>
        </details>

        {item.receipt.verdict === 'review' && (
          <div className="pb-review-first-action">
            {!confirmReviewCleanup ? (
              <button
                type="button"
                className="pb-btn"
                disabled={!itemCleanupAuthorized}
                onClick={() => setConfirmReviewCleanup(true)}
              >
                {itemCleanupAuthorized
                  ? 'Review Trash action'
                  : item.deletionAuthorized
                    ? 'Complete a new scan to clean'
                    : 'Cleanup unavailable for this path'}
              </button>
            ) : (
              <div
                className="pb-review-confirm-box"
                role="group"
                aria-label="Confirm Review-first cleanup"
              >
                <p>
                  Move only this item to Trash? Review-first items are never
                  permanently deleted.
                </p>
                <div className="pb-actions">
                  <button
                    type="button"
                    className="pb-btn pb-btn--primary"
                    disabled={cleanupPending || !itemCleanupAuthorized}
                    onClick={() => onCleanReviewItem(item)}
                  >
                    {cleanupPending
                      ? 'Moving to Trash…'
                      : 'Confirm one-item Trash cleanup'}
                  </button>
                  <button
                    type="button"
                    className="pb-btn"
                    disabled={cleanupPending}
                    onClick={() => setConfirmReviewCleanup(false)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    </dialog>
  )
}
