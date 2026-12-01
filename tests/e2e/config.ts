import { Config, Effect } from 'effect'
import { E2ERunConfig, E2EServerMode } from './harness/domain'

export const loadE2ERunConfig = Effect.fn('loadE2ERunConfig')(function* () {
  const values = yield* Config.all({
    ci: Config.Boolean('CI').pipe(Config.withDefault(false)),
    workers: Config.Int('E2E_WORKERS').pipe(Config.withDefault(1)),
    port: Config.Port('E2E_PORT').pipe(Config.withDefault(3100)),
    serverMode: Config.schema(E2EServerMode, 'E2E_SERVER_MODE').pipe(
      Config.withDefault('production'),
    ),
  })

  return new E2ERunConfig(values)
})
