import { useEffect, useState } from 'react'
import type { ScanProgress } from '../domain/gateway'
import { formatBytes } from './format-bytes'
import { LoadingSpinner } from './scanner-shared'

export type ScanStage = ScanProgress['phase'] | 'classifying' | 'preparing'

export interface ScanActivity extends Omit<ScanProgress, 'phase'> {
  phase: ScanStage
  processedItems?: number
  totalItems?: number
}

function formatElapsed(seconds: number): string {
  const minutes = Math.floor(seconds / 60)
  const remainder = seconds % 60
  return `${minutes}:${remainder.toString().padStart(2, '0')}`
}

/**
 * One honest status while the walk runs, one simple busy status while results
 * are prepared. The line protocol phase stays the source of truth; the screen
 * never fabricates a percentage or a checklist of internal phases.
 */
export function ScanningScreen(props: {
  progress: ScanActivity
  cancelRequested: boolean
  error: string | null
  onCancel: () => void
}) {
  const [elapsedSeconds, setElapsedSeconds] = useState(0)
  const walking = props.progress.phase === 'walking'
  const cancellable = walking || props.progress.phase === 'finalizing'
  const processedItems = props.progress.processedItems
  const totalItems = props.progress.totalItems
  const hasDeterminateIndexing =
    !walking &&
    processedItems !== undefined &&
    totalItems !== undefined &&
    totalItems > 0
  const indexPercent = hasDeterminateIndexing
    ? Math.min(
        100,
        Math.max(0, Math.round((processedItems / totalItems) * 100)),
      )
    : null
  const rateLabel =
    elapsedSeconds > 0
      ? `${Math.round(props.progress.entriesSeen / elapsedSeconds).toLocaleString()}/s`
      : '—'

  useEffect(() => {
    const startedAt = Date.now()
    const timer = window.setInterval(() => {
      setElapsedSeconds(Math.floor((Date.now() - startedAt) / 1000))
    }, 1000)
    return () => window.clearInterval(timer)
  }, [])

  return (
    <section
      className="pb-workspace pb-workspace--centered"
      aria-label="Scanning"
    >
      <div className="pb-screen-scroll">
        <div className="pb-sheet pb-sheet--narrow pb-scanning-sheet">
          <div className="pb-scan-header">
            <LoadingSpinner size="md" />
            <div className="pb-scan-stage" role="status" aria-live="polite">
              <strong>{walking ? 'Walking files' : 'Finishing scan…'}</strong>
              <span>
                {walking
                  ? 'Reading folders and measuring files.'
                  : 'Preparing the results for Explorer.'}
              </span>
            </div>
          </div>

          <div
            className={`pb-progressbar ${indexPercent === null ? 'pb-progressbar--indeterminate' : ''}`}
            role="progressbar"
            aria-label={walking ? 'Scanning files' : 'Indexing scan results'}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={indexPercent ?? undefined}
          >
            <div
              className="pb-progressbar-fill"
              data-testid="scan-progress-fill"
              style={
                indexPercent === null
                  ? undefined
                  : { width: `${indexPercent}%` }
              }
            />
          </div>

          {props.progress.currentDir.length > 0 && (
            <div className="pb-process-path">
              <span className="pb-process-path-label">
                {walking ? 'Active path' : 'Completed walk'}
              </span>
              <p className="pb-current-path" title={props.progress.currentDir}>
                {walking
                  ? props.progress.currentDir
                  : `Finished walking ${props.progress.currentDir}`}
              </p>
            </div>
          )}

          <div className="pb-stats">
            <div className="pb-stat-cell">
              <strong className="pb-num">
                {props.progress.entriesSeen.toLocaleString()}
              </strong>
              <span>entries seen</span>
            </div>
            <div className="pb-stat-cell">
              <strong className="pb-num">
                {formatBytes(props.progress.bytesSeen)}
              </strong>
              <span>counted so far</span>
            </div>
            <div className="pb-stat-cell">
              <strong className="pb-num">
                {formatElapsed(elapsedSeconds)}
              </strong>
              <span>elapsed</span>
            </div>
            <div className="pb-stat-cell">
              <strong className="pb-num">
                {walking
                  ? rateLabel
                  : hasDeterminateIndexing
                    ? `${processedItems.toLocaleString()} / ${totalItems.toLocaleString()}`
                    : '—'}
              </strong>
              <span>{walking ? 'rate' : 'indexed'}</span>
            </div>
          </div>

          {props.error !== null && (
            <p className="pb-permanent-warn" role="status">
              {props.error}
            </p>
          )}

          <div className="pb-scanning-actions">
            <button
              type="button"
              className="pb-btn"
              disabled={props.cancelRequested || !cancellable}
              onClick={props.onCancel}
            >
              {props.cancelRequested
                ? 'Stopping…'
                : cancellable
                  ? 'Cancel and keep partial results'
                  : 'File walk complete'}
            </button>
          </div>
        </div>
      </div>
    </section>
  )
}
