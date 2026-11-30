/**
 * Explicit adapter between the TanStack app and the Tauri scan commands.
 *
 * Repo policy: Tauri capabilities sit behind typed adapters so desktop
 * routes never touch `invoke` directly. External payloads are parsed with
 * Effect Schema at this boundary — never narrowed ad hoc — before they
 * become domain values:
 *
 * - Progress events arrive as JSON (snake_case serde fields) and decode into
 *   a camelCase snapshot.
 * - The completed scan arrives as a handle for the disk-backed result store.
 */

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { Cause, Effect, Schema } from 'effect'

/** Wire form of ScanOptions — field names match the Rust serde struct. */
export interface ScanOptionsWire {
  target: string
  stale_secs: number
  large_bytes: number
  preserve_prefixes: string[]
  home_path: string
  now_epoch_secs: number
}

export interface NativeScanHandle {
  scanId: string
  cancelled: boolean
}

export interface ScanAdapterDependencies {
  invoke: typeof invoke
  listen: typeof listen
}

export interface ProgressSnapshot {
  entriesSeen: number
  bytesSeen: number
  currentDir: string
  phase: 'walking' | 'finalizing' | 'decoding'
}

const ProgressSnapshotWire = Schema.Struct({
  entries_seen: Schema.Number,
  bytes_seen: Schema.Number,
  current_dir: Schema.String,
  phase: Schema.Union([
    Schema.Literal('walking'),
    Schema.Literal('finalizing'),
  ]),
})

const decodeProgressSnapshot = Schema.decodeUnknownSync(ProgressSnapshotWire)

const NativeScanHandleValue = Schema.Opaque<NativeScanHandle>()(
  Schema.Struct({
    scanId: Schema.String,
    cancelled: Schema.Boolean,
  }),
)

const decodeNativeScanHandle = Schema.decodeUnknownSync(NativeScanHandleValue)
const decodeOptionalNativeScanHandle = Schema.decodeUnknownSync(
  Schema.NullOr(NativeScanHandleValue),
)
const decodeCancelResult = Schema.decodeUnknownSync(Schema.Boolean)

const defaultDependencies = {
  invoke,
  listen,
} satisfies ScanAdapterDependencies

export class ScanAdapterError extends Error {
  readonly cause: unknown

  constructor(message: string, cause?: unknown) {
    super(message)
    this.name = 'ScanAdapterError'
    this.cause = cause
  }
}

function describeBoundaryCause(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

/**
 * Start a scan and await its completion. Progress snapshots stream through
 * the optional callback while the command runs; the resolved value identifies
 * the disk-backed result store.
 */
export const startScan = (
  options: ScanOptionsWire,
  onProgress?: (snapshot: ProgressSnapshot) => void,
  dependencies: ScanAdapterDependencies = defaultDependencies,
): Effect.Effect<NativeScanHandle, ScanAdapterError> =>
  Effect.tryPromise({
    try: async () => {
      if (
        !Number.isFinite(options.stale_secs) ||
        options.stale_secs < 0 ||
        !Number.isFinite(options.large_bytes) ||
        options.large_bytes < 0
      ) {
        throw new Error('Scan thresholds must be finite non-negative numbers.')
      }
      const listener = onProgress
        ? await dependencies.listen<unknown>('scan://progress', (event) => {
            try {
              const snapshot = decodeProgressSnapshot(event.payload)
              onProgress({
                entriesSeen: snapshot.entries_seen,
                bytesSeen: snapshot.bytes_seen,
                currentDir: snapshot.current_dir,
                phase: snapshot.phase,
              })
            } catch (cause) {
              Effect.runSync(
                Effect.logError(Cause.fail(cause)).pipe(
                  Effect.annotateLogs({
                    component: 'scan-adapter',
                    boundary: 'tauri-scan-progress',
                  }),
                ),
              )
            }
          })
        : null
      try {
        return decodeNativeScanHandle(
          await dependencies.invoke<unknown>('start_scan', { options }),
        )
      } finally {
        await listener?.()
      }
    },
    catch: (cause) =>
      new ScanAdapterError(
        `start_scan failed inside the Tauri boundary: ${describeBoundaryCause(cause)}`,
        cause,
      ),
  })

/** Cancel the live scan. Resolves false when nothing was running. */
export const cancelScan = (
  dependencies: ScanAdapterDependencies = defaultDependencies,
): Effect.Effect<boolean, ScanAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      decodeCancelResult(await dependencies.invoke<unknown>('cancel_scan')),
    catch: (cause) =>
      new ScanAdapterError(
        `cancel_scan failed inside the Tauri boundary: ${describeBoundaryCause(cause)}`,
        cause,
      ),
  })

/**
 * Incrementally refresh the latest completed scan store after a confirmed
 * cleanup or restore. Resolves `null` when a full scan is required.
 */
export const refreshScanSubtrees = (
  options: ScanOptionsWire,
  dependencies: ScanAdapterDependencies = defaultDependencies,
): Effect.Effect<NativeScanHandle | null, ScanAdapterError> =>
  Effect.tryPromise({
    try: async () => {
      if (
        !Number.isFinite(options.stale_secs) ||
        options.stale_secs < 0 ||
        !Number.isFinite(options.large_bytes) ||
        options.large_bytes < 0
      ) {
        throw new Error('Scan thresholds must be finite non-negative numbers.')
      }
      return decodeOptionalNativeScanHandle(
        await dependencies.invoke<unknown>('refresh_scan_subtrees', {
          options,
        }),
      )
    },
    catch: (cause) =>
      new ScanAdapterError(
        `refresh_scan_subtrees failed inside the Tauri boundary: ${describeBoundaryCause(cause)}`,
        cause,
      ),
  })
