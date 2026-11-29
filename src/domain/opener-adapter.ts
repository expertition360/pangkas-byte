/**
 * External URL opener adapter shared across desktop (Tauri) and web preview.
 *
 * Only explicitly allowlisted URLs can be opened from the desktop boundary.
 */

import { invoke, isTauri } from '@tauri-apps/api/core'
import { Effect, Schema } from 'effect'

export const EXPERTITION360_URL = 'https://expertition360.com' as const

export type AllowedExternalUrl = typeof EXPERTITION360_URL

export class ExternalOpenerError extends Schema.TaggedError<ExternalOpenerError>()(
  'ExternalOpenerError',
  {
    url: Schema.String,
    message: Schema.String,
    cause: Schema.Defect(),
  },
) {}

export interface ExternalOpenerDeps {
  readonly isDesktop?: () => boolean
  readonly invokeCommand?: (
    command: 'open_external_url',
    args: { readonly url: AllowedExternalUrl },
  ) => Promise<void>
  readonly openWindow?: (
    url: AllowedExternalUrl,
    target: string,
    features: string,
  ) => void
}

function defaultInvokeOpen(
  command: 'open_external_url',
  args: { readonly url: AllowedExternalUrl },
): Promise<void> {
  return invoke<void>(command, args)
}

function defaultOpenWindow(
  url: AllowedExternalUrl,
  target: string,
  features: string,
): void {
  if ('window' in globalThis) {
    window.open(url, target, features)
  }
}

export function isDesktopExternalOpener(): boolean {
  return isTauri()
}

export const openExternalUrlEffect = Effect.fn('openExternalUrl')(function* (
  url: AllowedExternalUrl,
  deps: ExternalOpenerDeps = {},
): Effect.fn.Return<void, ExternalOpenerError> {
  const desktop = (deps.isDesktop ?? isTauri)()
  if (desktop) {
    const invokeCommand = deps.invokeCommand ?? defaultInvokeOpen
    yield* Effect.tryPromise({
      try: () => invokeCommand('open_external_url', { url }),
      catch: (cause) =>
        new ExternalOpenerError({
          url,
          message: `Failed to open ${url} through the desktop shell.`,
          cause,
        }),
    })
    return
  }

  const openWindow = deps.openWindow ?? defaultOpenWindow
  yield* Effect.try({
    try: () => {
      openWindow(url, '_blank', 'noopener,noreferrer')
    },
    catch: (cause) =>
      new ExternalOpenerError({
        url,
        message: `Failed to open ${url} in the browser.`,
        cause,
      }),
  })
})

export function openExternalUrl(
  url: AllowedExternalUrl,
  deps: ExternalOpenerDeps = {},
): Promise<boolean> {
  return Effect.runPromise(
    openExternalUrlEffect(url, deps).pipe(
      Effect.as(true),
      Effect.tapCause((cause) =>
        Effect.logError(cause).pipe(
          Effect.annotateLogs({
            component: 'external-opener',
            boundary: 'tauri-open-external-url',
          }),
        ),
      ),
      Effect.catch(() => Effect.succeed(false)),
    ),
  )
}
