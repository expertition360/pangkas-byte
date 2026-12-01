import { assert, describe, it } from '@effect/vitest'
import { Effect } from 'effect'
import { Foundation, loadFoundation } from './foundation'

describe('Foundation', () => {
  it.effect('exposes every reusable application layer', () =>
    Effect.gen(function* () {
      const result = yield* loadFoundation()

      assert.strictEqual(result.stack.length, 6)
      assert.isTrue(
        result.stack.some((item) => item.name === 'Effect TypeScript v4'),
      )
    }).pipe(Effect.provide(Foundation.layer)),
  )
})
