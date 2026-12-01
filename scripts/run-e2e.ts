import { BunRuntime, BunServices } from '@effect/platform-bun'
import { Array as Arr, Effect } from 'effect'
import { runE2ESuite } from '../tests/e2e/harness/runner'

const rawArgs = Arr.drop(process.argv, 2)
const devMode = rawArgs.includes('--dev')
if (devMode && process.env.E2E_SERVER_MODE === undefined) {
  process.env.E2E_SERVER_MODE = 'development'
}
const playwrightArgs = rawArgs.filter((arg) => arg !== '--dev')

runE2ESuite(playwrightArgs).pipe(
  Effect.scoped,
  Effect.provide(BunServices.layer),
  BunRuntime.runMain,
)
