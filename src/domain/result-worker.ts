import { PreparedResultModel } from './result-model'
import { decodeScanResult } from './scan-wire'
import { Cause, Effect, Option } from 'effect'
import {
  decodeResultWorkerCommand,
  decodeResultWorkerRequestIdentity,
  type ResultWorkerResponse,
} from './result-worker-protocol'

interface WorkerScope {
  onmessage: ((event: MessageEvent<unknown>) => void) | null
  postMessage(message: ResultWorkerResponse): void
}

// SAFETY: Vite loads this module only through `new Worker(..., { type: 'module' })`.
// The dedicated worker global implements this intentionally small message surface.
const scope = globalThis as WorkerScope
let model: PreparedResultModel | null = null

function post(message: ResultWorkerResponse): void {
  scope.postMessage(message)
}

scope.onmessage = (event) => {
  const identity = Option.getOrUndefined(
    decodeResultWorkerRequestIdentity(event.data),
  )
  try {
    const command = decodeResultWorkerCommand(event.data)
    if (command.type === 'initialize') {
      post({ type: 'activity', phase: 'decoding' })
      const result =
        command.source.kind === 'encoded'
          ? decodeScanResult(new Uint8Array(command.source.bytes))
          : command.source.result
      post({ type: 'activity', phase: 'classifying', processed: 0 })
      model = new PreparedResultModel(
        result,
        command.info,
        command.settings,
        (processed, total) => {
          post({
            type: 'activity',
            phase: 'classifying',
            processed,
            total,
          })
        },
      )
      post({ type: 'activity', phase: 'preparing' })
      post({ type: 'ready', value: model.ready() })
      return
    }

    if (model === null) {
      post({
        type: 'failure',
        requestId: command.requestId,
        message: 'Result worker is not initialized.',
      })
      return
    }

    switch (command.operation) {
      case 'page':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'page',
          value: model.page(command.filter, command.pageIndex),
        })
        break
      case 'receipt':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'receipt',
          value: model.receipt(command.path),
        })
        break
      case 'review':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'review',
          value: model.review(command.paths),
        })
        break
      case 'reviewChunk':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'reviewChunk',
          value: model.reviewChunk(command.paths, command.offset),
        })
        break
      case 'selectionView':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'selectionView',
          value: model.selectionView(command.selection, command.paths),
        })
        break
      case 'reviewSelectionChunk':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'reviewSelectionChunk',
          value: model.reviewSelectionChunk(command.selection, command.offset),
        })
        break
      case 'treemap':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'treemap',
          value: model.treemap(command.path, command.detail),
        })
        break
      case 'treeWindow':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'treeWindow',
          value: model.treeWindow(command.query),
        })
        break
      case 'treeChildren':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'treeChildren',
          value: model.treeChildren(command.query),
        })
        break
      case 'treeReveal':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'treeReveal',
          value: model.treeReveal(command.query),
        })
        break
      case 'treeSelection':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'treeSelection',
          value: model.treeSelection(command.selection, command.paths),
        })
        break
      case 'treeSelectionStatuses':
        post({
          type: 'response',
          requestId: command.requestId,
          operation: 'treeSelectionStatuses',
          value: model.treeSelectionStatuses(command.selection, command.paths),
        })
        break
    }
  } catch (error) {
    Effect.runSync(
      Effect.logError(Cause.fail(error)).pipe(
        Effect.annotateLogs({
          component: 'result-worker',
          boundary: 'worker-message',
        }),
      ),
    )
    post({
      type: 'failure',
      requestId: identity?.requestId,
      message: error instanceof Error ? error.message : String(error),
    })
  }
}
