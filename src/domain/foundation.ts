import { Array as Arr, Context, Effect, Layer, Schema } from 'effect'

export class StackItem extends Schema.Class<StackItem>('StackItem')({
  name: Schema.NonEmptyString,
  role: Schema.NonEmptyString,
}) {}

const Stack = Schema.Array(StackItem)

const decodeStack = Schema.decodeUnknownSync(Stack)

export class Foundation extends Context.Service<
  Foundation,
  {
    readonly stack: Effect.Effect<ReadonlyArray<StackItem>>
    readonly summary: Effect.Effect<string>
  }
>()('pangkas-byte/domain/Foundation') {
  static readonly layer = Layer.succeed(
    Foundation,
    Foundation.of({
      stack: Effect.succeed(
        decodeStack([
          { name: 'Bun', role: 'runtime and workspace' },
          { name: 'Effect TypeScript v4', role: 'typed domain and effects' },
          { name: 'TanStack Start', role: 'web application framework' },
          { name: 'React + Vite', role: 'interface and build pipeline' },
          { name: 'Tauri 2', role: 'desktop application shell' },
          { name: 'Astro Starlight', role: 'product documentation' },
        ]),
      ),
      summary: Effect.succeed(
        'A shared typed foundation for web and desktop products.',
      ),
    }),
  )
}

export const loadFoundation = Effect.fn('loadFoundation')(function* () {
  const foundation = yield* Foundation
  const [stack, summary] = yield* Effect.all([
    foundation.stack,
    foundation.summary,
  ])

  return {
    stack: Arr.fromIterable(stack),
    summary,
  }
})

export const foundation = Effect.runSync(
  loadFoundation().pipe(Effect.provide(Foundation.layer)),
)
