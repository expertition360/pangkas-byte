/**
 * Settings persistence adapter (SPEC §8): user knobs live as JSON in the OS
 * app-config directory via Tauri commands. Web preview keeps session-only
 * defaults — the desktop shell owns the file.
 */

import { invoke } from '@tauri-apps/api/core'
import { Effect, Schema } from 'effect'
import { ScanAdapterError } from './scan-adapter'
import type { UserSettings } from './gateway'

const SettingsWire = Schema.Struct({
  stale_secs: Schema.Finite.check(
    Schema.isBetween({ minimum: 3_600, maximum: 10 * 365 * 86_400 }),
  ),
  large_bytes: Schema.Finite.check(
    Schema.isBetween({ minimum: 1_024, maximum: 1_024 ** 4 }),
  ),
})

const decodeSettingsWire = Schema.decodeUnknownSync(SettingsWire)

function wireToDomain(wire: {
  stale_secs: number
  large_bytes: number
}): UserSettings {
  return {
    staleDays: Math.max(1, Math.round(wire.stale_secs / 86_400)),
    largeMb: Math.max(1, Math.round(wire.large_bytes / (1024 * 1024))),
  }
}

export const getSettings = (): Effect.Effect<UserSettings, ScanAdapterError> =>
  Effect.tryPromise({
    try: async () => {
      const wire = decodeSettingsWire(await invoke<unknown>('get_settings'))
      return wireToDomain(wire)
    },
    catch: (cause) => new ScanAdapterError('get_settings failed', cause),
  })

export const saveSettings = (
  settings: UserSettings,
): Effect.Effect<UserSettings, ScanAdapterError> =>
  Effect.tryPromise({
    try: async () => {
      const validated = decodeSettingsWire({
        stale_secs: Math.round(settings.staleDays) * 86_400,
        large_bytes: Math.round(settings.largeMb) * 1024 * 1024,
      })
      const wire = decodeSettingsWire(
        await invoke<unknown>('save_settings', {
          staleSecs: validated.stale_secs,
          largeBytes: validated.large_bytes,
        }),
      )
      return wireToDomain(wire)
    },
    catch: (cause) => new ScanAdapterError('save_settings failed', cause),
  })
