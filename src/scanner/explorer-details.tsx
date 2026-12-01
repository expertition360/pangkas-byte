import type { Ref } from 'react'
import type { ResultTreeRow } from '../domain/result-model'
import { formatBytes } from './format-bytes'

export type ExplorerDetailsRow = Pick<
  ResultTreeRow,
  | 'path'
  | 'name'
  | 'verdict'
  | 'large'
  | 'stale'
  | 'reason'
  | 'visible'
  | 'contextOnly'
  | 'deletionAuthorized'
  | 'childrenComplete'
  | 'omittedChildrenCount'
  | 'omittedChildrenBytes'
  | 'includedByPath'
  | 'includedByName'
>

export interface ExplorerDetailsProps {
  /** The row that currently owns Explorer focus, or null before any focus. */
  row: ExplorerDetailsRow | null
  scanRootPath: string
  selectionBusy: boolean
  sectionRef?: Ref<HTMLElement>
  onDeselectParent: (path: string) => void
  onOpenReceipt: (path: string) => void
  onShowInTree?: (path: string) => void
  onEscape: () => void
}

/** The reason shown for a focused row, including its view-only state. */
export function explorerRowReason(row: ExplorerDetailsRow): string {
  return !row.visible && !row.contextOnly
    ? 'View only: not a cleanup candidate.'
    : row.reason
}

/** A short state label separating root, context, and view-only rows. */
export function explorerRowStateLabel(
  row: ExplorerDetailsRow,
  scanRootPath: string,
): string | null {
  if (row.path === scanRootPath) return 'Scan root.'
  if (row.contextOnly) return 'Context ancestor. Contains matching items.'
  if (!row.visible) return 'View only.'
  if (!row.deletionAuthorized) {
    return row.reason.startsWith('held back:')
      ? 'Protected path. Cleanup is blocked.'
      : 'Cleanup unavailable because this path was not authorized by the scan.'
  }
  return null
}

/** Omission text for a folder whose children are not fully represented. */
export function explorerRowOmission(row: ExplorerDetailsRow): string | null {
  if (row.childrenComplete) return null
  const omitted =
    row.omittedChildrenCount === null || row.omittedChildrenCount === 0
      ? 'Some contents are unavailable in this result.'
      : `${row.omittedChildrenCount.toLocaleString()} items omitted from this result.`
  if (row.omittedChildrenBytes !== null && row.omittedChildrenBytes > 0) {
    return `${omitted} ${formatBytes(row.omittedChildrenBytes)} omitted.`
  }
  return omitted
}

/** Whether the row can open the read-only receipt drawer. */
export function explorerReceiptPath(
  row: ExplorerDetailsRow,
  scanRootPath: string,
): string | null {
  if (row.path === scanRootPath || !row.visible) return null
  return row.path
}

export function ExplorerItemDetails(props: ExplorerDetailsProps) {
  const row = props.row
  const stateLabel =
    row === null ? null : explorerRowStateLabel(row, props.scanRootPath)
  const reason = row === null ? null : explorerRowReason(row)
  const omission = row === null ? null : explorerRowOmission(row)
  const receiptPath =
    row === null ? null : explorerReceiptPath(row, props.scanRootPath)
  const includedBy =
    row === null ? null : (row.includedByName ?? row.includedByPath)

  return (
    <section
      ref={props.sectionRef}
      className="pb-explorer-details"
      data-testid="explorer-details"
      aria-label={
        row === null
          ? 'Focused item details'
          : `Focused item details: ${row.name}`
      }
      tabIndex={-1}
      onKeyDown={(event) => {
        if (event.key !== 'Escape') return
        event.preventDefault()
        props.onEscape()
      }}
    >
      <div key={row?.path ?? 'empty'} className="pb-explorer-details-copy">
        <h3 className="pb-explorer-details-heading">Item details</h3>
        {row === null ? (
          <p className="pb-explorer-details-empty">
            Focus a row to see its full path, reason, flags, and receipt.
          </p>
        ) : (
          <>
            <div className="pb-explorer-details-title">
              <strong>{row.name}</strong>
              <span
                className="pb-explorer-details-verdict"
                data-verdict={row.verdict}
              >
                {row.verdict === 'safe' ? 'Safe to clean' : 'Review first'}
              </span>
              {row.large && (
                <span className="pb-badge pb-badge--flag">Large</span>
              )}
              {row.stale && (
                <span className="pb-badge pb-badge--flag">Stale</span>
              )}
            </div>
            <code
              className="pb-full-path"
              data-testid="explorer-details-path"
              title={row.path}
            >
              {row.path}
            </code>
            <p
              className="pb-reason"
              data-testid="explorer-details-reason"
              title={`${stateLabel === null ? '' : `${stateLabel} `}${reason}`}
            >
              {stateLabel !== null && (
                <span className="pb-explorer-details-state">{stateLabel} </span>
              )}
              {reason}
            </p>
            {omission !== null && (
              <p
                className="pb-permanent-warn"
                data-testid="explorer-details-omission"
              >
                {omission}
              </p>
            )}
            {includedBy !== null && row.includedByPath !== null && (
              <p
                className="pb-selection-inherited"
                data-testid="explorer-details-inherited"
              >
                Included via {includedBy}{' '}
                <button
                  type="button"
                  className="pb-selection-parent-action"
                  disabled={props.selectionBusy}
                  onClick={() => props.onDeselectParent(row.includedByPath!)}
                >
                  Deselect parent
                </button>
              </p>
            )}
          </>
        )}
      </div>
      {(receiptPath !== null ||
        (props.onShowInTree !== undefined &&
          row !== null &&
          row.path !== props.scanRootPath)) && (
        <div className="pb-explorer-details-actions">
          {props.onShowInTree !== undefined &&
            row !== null &&
            row.path !== props.scanRootPath && (
              <button
                type="button"
                className="pb-btn pb-btn--compact"
                aria-label={`Show ${row.path} in tree`}
                onClick={() => props.onShowInTree?.(row.path)}
              >
                Show in tree
              </button>
            )}
          {receiptPath !== null && (
            <button
              type="button"
              className="pb-receipt-button"
              aria-label={`View receipt for ${receiptPath}`}
              onClick={() => props.onOpenReceipt(receiptPath)}
            >
              View receipt
            </button>
          )}
        </div>
      )}
    </section>
  )
}
