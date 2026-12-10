/**
 * Native folder-picker and macOS App Sandbox grant adapter (desktop shell
 * only). Web preview has no dialog plugin, so callers must feature-detect via
 * the gateway kind.
 */

import { invoke } from '@tauri-apps/api/core'
import { open } from '@tauri-apps/plugin-dialog'
import { Effect, Schema } from 'effect'
import { ScanAdapterError } from './scan-adapter'

/** The dialog resolves to a path string, or null when cancelled. */
const PickedFolder = Schema.Union([Schema.Null, Schema.String])
const GrantedRoots = Schema.Array(Schema.String)

function normalizePosixPath(raw: string): string {
  const trimmed = raw.trim().replaceAll('\\', '/')
  if (trimmed === '' || trimmed === '/') return '/'
  return trimmed.replace(/\/+$/, '').toLowerCase()
}

/**
 * Return `true` when `targetPath` is covered by an already-granted macOS App
 * Sandbox security-scoped root (exact match or ancestor directory).
 */
export function hasSandboxGrant(
  targetPath: string,
  grantedRoots: readonly string[],
): boolean {
  const target = normalizePosixPath(targetPath)
  return grantedRoots.some((rootRaw) => {
    const root = normalizePosixPath(rootRaw)
    if (root === '/') return true
    return target === root || target.startsWith(`${root}/`)
  })
}

export const pickFolder = (
  defaultPath?: string,
): Effect.Effect<string | null, ScanAdapterError> =>
  Effect.tryPromise({
    try: async () => {
      const selected = Schema.decodeUnknownSync(PickedFolder)(
        await open({ directory: true, multiple: false, defaultPath }),
      )
      return selected
    },
    catch: (cause) => new ScanAdapterError('folder picker failed', cause),
  })

/**
 * Persist and activate a macOS App Sandbox security-scoped bookmark for a
 * user-selected directory. Returns an empty array outside macOS App Sandbox.
 */
export const registerSandboxGrant = (
  path: string,
  invokeCommand: typeof invoke = invoke,
): Effect.Effect<readonly string[], ScanAdapterError> =>
  Effect.tryPromise({
    try: async () =>
      Schema.decodeUnknownSync(GrantedRoots)(
        await invokeCommand<unknown>('register_sandbox_grant', { path }),
      ),
    catch: (cause) =>
      new ScanAdapterError('sandbox folder grant failed', cause),
  })
