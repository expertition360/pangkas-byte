import { Schema } from 'effect'

export const E2EServerMode = Schema.Literals([
  'development',
  'production',
]).annotate({
  title: 'E2EServerMode',
  description: 'The server used by a managed browser test run.',
})

export type E2EServerMode = typeof E2EServerMode.Type

export class E2ERunConfig extends Schema.Class<E2ERunConfig>('E2ERunConfig')({
  ci: Schema.Boolean,
  workers: Schema.Int,
  port: Schema.Int,
  serverMode: E2EServerMode,
}) {
  get baseUrl() {
    return `http://127.0.0.1:${this.port}`
  }
}

export class InvalidE2EConfiguration extends Schema.TaggedError<InvalidE2EConfiguration>()(
  'InvalidE2EConfiguration',
  { message: Schema.String },
) {}

export class E2EProcessFailure extends Schema.TaggedError<E2EProcessFailure>()(
  'E2EProcessFailure',
  {
    operation: Schema.String,
    cause: Schema.Defect(),
  },
) {}
