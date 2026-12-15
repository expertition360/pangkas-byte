import { CheckCircle, WarningCircle } from '@phosphor-icons/react'
import type { CleanupReceipt } from './cleanup-receipt'
import { formatBytes } from './format-bytes'
import {
  LoadingSpinner,
  type RefreshMode,
  type RefreshState,
} from './scanner-shared'

export function ReportScreen(props: {
  report: CleanupReceipt
  pending: boolean
  onRestore: () => void
  onRetryFailed: () => void
  refreshState: RefreshState
  refreshMode?: RefreshMode
  refreshError: string | null
  onRetryRefresh: () => void
  onViewResults: () => void
  onScanAgain: () => void
  onBackToStart: () => void
}) {
  const actionWord =
    props.report.mode === 'trash' ? 'moved to Trash' : 'permanently deleted'
  const hasIssues =
    props.report.outcome !== 'confirmed' ||
    props.report.incomplete ||
    props.report.failureCount > 0 ||
    props.report.skippedCount > 0
  const StatusIcon = hasIssues ? WarningCircle : CheckCircle

  return (
    <section
      className="pb-workspace pb-workspace--centered"
      aria-label="Cleanup receipt"
    >
      <div className="pb-screen-scroll">
        <div className="pb-sheet">
          <div className="pb-report-header">
            <div className="pb-report-header-main">
              <div
                className={`pb-report-icon ${hasIssues ? 'pb-report-icon--warning' : 'pb-report-icon--success'}`}
                aria-hidden="true"
              >
                <StatusIcon weight="fill" />
              </div>
              <div>
                <h2 className="pb-sheet-title">
                  {props.report.outcome === 'unconfirmed'
                    ? 'Cleanup outcome unconfirmed'
                    : props.report.outcome === 'blocked'
                      ? 'Cleanup did not start'
                      : `${props.report.moved} of ${props.report.attempted} items ${actionWord}`}
                </h2>
                <p className="pb-sheet-subtitle pb-num">
                  {props.report.outcome === 'unconfirmed'
                    ? props.report.moved > 0
                      ? `Known result: ${props.report.moved.toLocaleString()} of ${props.report.attempted.toLocaleString()} items completed before the latest outcome became unconfirmed.`
                      : `Pangkas Byte could not confirm how many of ${props.report.attempted.toLocaleString()} items changed.`
                    : props.report.outcome === 'blocked'
                      ? `${props.report.attempted.toLocaleString()} selected item${props.report.attempted === 1 ? '' : 's'} remained unchanged.`
                      : `${formatBytes(props.report.bytes)} ${props.report.mode === 'trash' ? 'moved' : 'freed'} · just now`}
                </p>
              </div>
            </div>
          </div>

          {props.report.incomplete && (
            <div className="pb-coverage-warning" role="status">
              <strong>
                Cleanup stopped before the full selection finished.
              </strong>
              <span>
                {props.report.outcome === 'unconfirmed'
                  ? 'The filesystem outcome is unknown. Check the selected paths or Trash before taking another action.'
                  : props.report.outcome === 'blocked'
                    ? 'No filesystem mutation started.'
                    : `${props.report.processed.toLocaleString()} of ${props.report.attempted.toLocaleString()} items reached cleanup; remaining items were not changed.`}
              </span>
              {props.report.incompleteReason !== null && (
                <span>{props.report.incompleteReason}</span>
              )}
            </div>
          )}

          {props.report.warning !== null && (
            <div className="pb-coverage-warning" role="status">
              {props.report.warning}
            </div>
          )}

          {props.report.outcome === 'unconfirmed' ? (
            <div className="pb-coverage-warning" role="alert">
              Do not assume that no items moved. Review Trash and the selected
              paths before trying cleanup again.
            </div>
          ) : props.report.outcome === 'blocked' ? (
            <div className="pb-report-note">
              Cleanup was blocked before any item could be changed.
            </div>
          ) : props.report.mode === 'trash' ? (
            <div className="pb-report-note">
              {props.report.moved > 0
                ? 'Items were moved to Trash, not erased. Empty Trash to reclaim the disk space.'
                : 'No items were moved to Trash.'}
            </div>
          ) : props.report.moved > 0 ? (
            <div className="pb-permanent-row">
              Items were permanently deleted. This cannot be undone.
            </div>
          ) : (
            <div className="pb-report-note">
              No items were permanently deleted.
            </div>
          )}

          {props.report.retryUnavailableReason !== null && (
            <div className="pb-inline-error" role="alert">
              {props.report.retryUnavailableReason}
            </div>
          )}

          {props.report.failureCount > 0 && (
            <div className="pb-report-section">
              <div className="pb-reason pb-num">
                {props.report.failureCount.toLocaleString()} cleanup failure
                {props.report.failureCount === 1 ? '' : 's'} recorded.
              </div>
              {props.report.failures.length > 0 && (
                <ul className="pb-failures">
                  {props.report.failures.map((failure) => (
                    <li key={failure.path}>
                      <span className="pb-full-path">{failure.path}</span>
                      <span className="pb-failure-reason">
                        {failure.reason}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
              {props.report.failureCount > props.report.failures.length && (
                <div className="pb-reason pb-num" role="status">
                  Showing the first{' '}
                  {props.report.failures.length.toLocaleString()} of{' '}
                  {props.report.failureCount.toLocaleString()} failure details.
                </div>
              )}
              {props.report.retryableFailures > 0 ? (
                <div className="pb-actions">
                  <button
                    type="button"
                    className="pb-btn"
                    disabled={
                      props.pending ||
                      props.refreshState !== 'ready' ||
                      props.report.groupId === null ||
                      props.report.retryUnavailableReason !== null
                    }
                    onClick={props.onRetryFailed}
                  >
                    {props.pending ? 'Retrying failed…' : 'Retry failed'}
                  </button>
                </div>
              ) : (
                <div className="pb-reason">
                  These failures have an indeterminate filesystem outcome and
                  cannot be retried automatically.
                </div>
              )}
            </div>
          )}

          {props.report.skippedCount > 0 && (
            <div className="pb-report-section">
              <div className="pb-reason pb-num">
                {props.report.skippedCount.toLocaleString()} item
                {props.report.skippedCount === 1 ? '' : 's'} skipped.
              </div>
              {props.report.skipped.length > 0 && (
                <ul className="pb-failures">
                  {props.report.skipped.map((item) => (
                    <li key={item.path}>
                      <span className="pb-full-path">{item.path}</span>
                      <span className="pb-skip-reason">
                        Skipped: {item.reason}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
              {props.report.skippedCount > props.report.skipped.length && (
                <div className="pb-reason pb-num" role="status">
                  Showing the first{' '}
                  {props.report.skipped.length.toLocaleString()} of{' '}
                  {props.report.skippedCount.toLocaleString()} skipped-item
                  details.
                </div>
              )}
            </div>
          )}

          {props.report.restoreState === 'success' && (
            <div className="pb-report-note" role="status">
              {props.report.restoreCount === 0
                ? 'No items were restored. They may no longer be in Trash.'
                : `${props.report.restoreCount?.toLocaleString()} item${props.report.restoreCount === 1 ? '' : 's'} restored from Trash.`}
            </div>
          )}
          {props.report.restoreState === 'error' && (
            <div className="pb-inline-error" role="alert">
              {props.report.restoreError}
            </div>
          )}

          <div className="pb-refresh-status" role="status">
            {props.refreshState === 'pending' && (
              <>
                <LoadingSpinner size="sm" />
                <span>
                  {props.refreshMode === 'incremental'
                    ? 'Updating changed folders in the background…'
                    : 'Refreshing the full scan target in the background…'}
                </span>
              </>
            )}
            {props.refreshState === 'ready' &&
              (props.refreshMode === 'incremental'
                ? 'Refreshed results are ready.'
                : 'Fresh full-target results are ready.')}
            {props.refreshState === 'partial' && props.refreshError}
            {props.refreshState === 'error' && props.refreshError}
          </div>
        </div>
      </div>

      <footer className="pb-cta-footer" data-testid="report-cta-footer">
        <div className="pb-footer-actions">
          <button
            type="button"
            className="pb-btn"
            disabled={props.pending}
            onClick={props.onBackToStart}
          >
            Back to start
          </button>
          <button
            type="button"
            className="pb-btn"
            disabled={props.pending}
            onClick={props.onScanAgain}
          >
            Scan again
          </button>
          {props.refreshState === 'error' && (
            <button
              type="button"
              className="pb-btn"
              disabled={props.pending}
              onClick={props.onRetryRefresh}
            >
              Retry rescan
            </button>
          )}
        </div>
        <div className="pb-footer-actions">
          {props.report.mode === 'trash' &&
            props.report.moved > 0 &&
            props.report.restoreState !== 'success' && (
              <button
                type="button"
                className="pb-btn"
                disabled={
                  props.pending ||
                  props.report.restoreState === 'pending' ||
                  props.refreshState === 'pending'
                }
                onClick={props.onRestore}
              >
                {props.report.restoreState === 'pending'
                  ? 'Restoring…'
                  : 'Restore last cleanup'}
              </button>
            )}
          {(props.refreshState === 'ready' ||
            props.refreshState === 'partial') && (
            <button
              type="button"
              className="pb-btn pb-btn--primary"
              disabled={props.pending}
              onClick={props.onViewResults}
            >
              {props.refreshState === 'ready'
                ? 'View refreshed results'
                : 'View partial results'}
            </button>
          )}
        </div>
      </footer>
    </section>
  )
}
