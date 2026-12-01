import { Effect } from 'effect'
import { ChildProcess, ChildProcessSpawner } from 'effect/process'
import { loadE2ERunConfig } from '../config'
import { E2EProcessFailure } from './domain'
import { acquireApplicationServer } from './server'

const runPlaywright = Effect.fn('runPlaywright')(function* (
  extraArguments: ReadonlyArray<string>,
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
  const exitCode = yield* spawner
    .exitCode(
      ChildProcess.make(
        'bunx',
        [
          'playwright',
          'test',
          '--config=tests/e2e/playwright.config.ts',
          ...extraArguments,
        ],
        {
          env: { PLAYWRIGHT_HTML_OPEN: 'never' },
          extendEnv: true,
          stdin: 'ignore',
          stdout: 'inherit',
          stderr: 'inherit',
        },
      ),
    )
    .pipe(
      Effect.mapError(
        (cause) => new E2EProcessFailure({ operation: 'playwright', cause }),
      ),
    )

  if (exitCode !== ChildProcessSpawner.ExitCode(0)) {
    return yield* new E2EProcessFailure({
      operation: 'playwright',
      cause: new Error(`Playwright exited with code ${exitCode}`),
    })
  }
})

export const runE2ESuite = Effect.fn('runE2ESuite')(function* (
  extraArguments: ReadonlyArray<string> = [],
) {
  const config = yield* loadE2ERunConfig()
  yield* acquireApplicationServer(config)
  yield* runPlaywright(extraArguments)
  yield* Effect.logInfo('Managed E2E suite passed').pipe(
    Effect.annotateLogs({
      component: 'e2e-harness',
      boundary: 'playwright',
      base_url: config.baseUrl,
    }),
  )
})
