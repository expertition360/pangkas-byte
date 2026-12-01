import { Effect, Match, Schedule, Schema, String as EffectString } from 'effect'
import { ChildProcess, ChildProcessSpawner } from 'effect/process'
import type { E2ERunConfig, E2EServerMode } from './domain'
import { E2EProcessFailure, InvalidE2EConfiguration } from './domain'

export class E2ECommand extends Schema.Class<E2ECommand>('E2ECommand')({
  executable: Schema.NonEmptyString,
  args: Schema.Array(Schema.String),
}) {}

export const buildServerCommand = (
  mode: E2EServerMode,
  port: number,
): E2ECommand =>
  Match.value(mode).pipe(
    Match.when(
      'development',
      () =>
        new E2ECommand({
          executable: 'bunx',
          args: ['vite', 'dev', '--port', `${port}`, '--strictPort'],
        }),
    ),
    Match.when(
      'production',
      () =>
        new E2ECommand({
          executable: 'bun',
          args: ['.output/server/index.mjs'],
        }),
    ),
    Match.exhaustive,
  )

const ensureValidConfig = Effect.fn('ensureValidE2EConfig')(function* (
  config: E2ERunConfig,
) {
  if (config.workers < 1) {
    return yield* new InvalidE2EConfiguration({
      message: 'E2E_WORKERS must be at least 1.',
    })
  }

  return config
})

const runBuild = Effect.fn('buildProductionApplication')(function* () {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
  const exitCode = yield* spawner
    .exitCode(
      ChildProcess.make('bunx', ['vite', 'build'], {
        stdin: 'ignore',
        stdout: 'inherit',
        stderr: 'inherit',
      }),
    )
    .pipe(
      Effect.mapError(
        (cause) => new E2EProcessFailure({ operation: 'vite-build', cause }),
      ),
    )

  if (exitCode !== ChildProcessSpawner.ExitCode(0)) {
    return yield* new E2EProcessFailure({
      operation: 'vite-build',
      cause: new Error(`Vite build exited with code ${exitCode}`),
    })
  }
})

const waitForServer = Effect.fn('waitForE2EServer')(function* (
  config: E2ERunConfig,
) {
  yield* Effect.tryPromise({
    try: async () => {
      const response = await fetch(config.baseUrl)
      if (!response.ok) {
        throw new Error(`Readiness request returned ${response.status}`)
      }
    },
    catch: (cause) =>
      new E2EProcessFailure({ operation: 'server-readiness', cause }),
  }).pipe(Effect.retry({ schedule: Schedule.spaced('500 millis'), times: 120 }))
})

export const acquireApplicationServer = Effect.fn('acquireApplicationServer')(
  function* (input: E2ERunConfig) {
    const config = yield* ensureValidConfig(input)
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner

    if (config.serverMode === 'production') {
      yield* runBuild()
    }

    const command = buildServerCommand(config.serverMode, config.port)
    yield* spawner
      .spawn(
        ChildProcess.make(command.executable, command.args, {
          env: { PORT: `${config.port}` },
          extendEnv: true,
          stdin: 'ignore',
          stdout: 'inherit',
          stderr: 'inherit',
        }),
      )
      .pipe(
        Effect.mapError(
          (cause) =>
            new E2EProcessFailure({ operation: 'server-start', cause }),
        ),
      )

    yield* waitForServer(config)
    yield* Effect.logInfo('Managed E2E server is ready').pipe(
      Effect.annotateLogs({
        component: 'e2e-harness',
        boundary: 'server-readiness',
        server_mode: config.serverMode,
        base_url: config.baseUrl,
      }),
    )

    return config
  },
)

export const describeServerCommand = (command: E2ECommand) =>
  EffectString.trim([command.executable, ...command.args].join(' '))
