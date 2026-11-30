/**
 * Native folder-picker adapter (desktop shell only). Web preview has no
 * dialog plugin, so callers must feature-detect via the gateway kind.
 */

import { open } from '@tauri-apps/plugin-dialog'
import { Effect, Schema } from 'effect'
import { ScanAdapterError } from './scan-adapter'

/** The dialog resolves to a path string, or null when cancelled. */
const PickedFolder = Schema.Union([Schema.Null, Schema.String])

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
