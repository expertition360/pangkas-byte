import type { BrowserContext, Page } from '@playwright/test'

export const fixture = {
  boundaryPath: '/Users/demo/.npm/explorer-boundary',
  nestedPath: '/Users/demo/.npm/explorer-boundary/item-090',
  nestedChildPath:
    '/Users/demo/.npm/explorer-boundary/item-090/nested-child.log',
  revealPath: '/Users/demo/.npm/explorer-reveal-target',
  tailPath: '/Users/demo/explorer-tail-parent',
  tailChildPath: '/Users/demo/explorer-tail-parent/tail-child.log',
  hiddenPath: '/Users/demo/.npm/explorer-boundary/item-319',
  contextPath: '/Users/demo/.npm/explorer-context',
  contextChildPath:
    '/Users/demo/.npm/explorer-context/Library/CloudStorage/review-item.log',
}

export interface TreeExplorerCounters {
  treeChildren: number
  treeReveal: number
  treeSelection: number
  treeSelectionStatuses: number
  treeWindow: number
  selectionView: number
}

export interface TreeExplorerControl {
  failNextTreePage: boolean
  holdNextTreemap: boolean
  heldTreemapPath: string | null
  treemapResponses: number
  releaseTreemap: () => void
  counters: TreeExplorerCounters
  resetCounters: () => void
  snapshotCounters: () => TreeExplorerCounters
}

export function treeControl(page: Page) {
  return page.evaluateHandle(() => {
    type WindowWithTreeControl = Window & {
      __pangkasByteTreeE2e?: TreeExplorerControl
    }
    // SAFETY: the init script defines __pangkasByteTreeE2e before navigation.
    const control = (window as WindowWithTreeControl).__pangkasByteTreeE2e
    if (control === undefined) throw new Error('Tree fixture is not installed.')
    return control
  })
}

export async function installLargeTreeFixture(
  target: Page | BrowserContext,
): Promise<void> {
  await target.addInitScript(
    ({
      boundaryPath,
      nestedChildPath,
      revealPath,
      tailPath,
      tailChildPath,
      hiddenPath,
      contextPath,
      contextChildPath,
    }) => {
      const nativeWorker = globalThis.Worker
      const now = 1_700_000_000
      const megabyte = 1024 * 1024

      type SyntheticFile = {
        path: string
        logicalBytes: number
        allocatedBytes: number
        modifiedTime: number
        isSymlink: boolean
        duplicateLink: boolean
        countsTowardUnique: boolean
      }
      type SyntheticDirectory = {
        path: string
        logicalBytes: number
        allocatedBytes: number
        allocatedKnown: boolean
        notableFiles: number
        directories: number
        foldedFiles: number
        foldedBytes: number
        ageBands: [
          { files: number; bytes: number },
          { files: number; bytes: number },
        ]
        unknownGaps: number
        estimated: boolean
        children: SyntheticNode[]
      }
      type SyntheticNode =
        | { kind: 'dir'; dir: SyntheticDirectory }
        | { kind: 'file'; file: SyntheticFile }

      const makeFile = (
        path: string,
        logicalBytes: number,
        modifiedTime = now - 3_600,
      ): SyntheticNode => ({
        kind: 'file',
        file: {
          path,
          logicalBytes,
          allocatedBytes: logicalBytes,
          modifiedTime,
          isSymlink: false,
          duplicateLink: false,
          countsTowardUnique: true,
        },
      })

      const makeDirectory = (
        path: string,
        children: SyntheticNode[],
      ): SyntheticNode => {
        let logicalBytes = 0
        let notableFiles = 0
        let directories = 0
        for (const child of children) {
          if (child.kind === 'dir') {
            logicalBytes += child.dir.logicalBytes
            notableFiles += child.dir.notableFiles
            directories += child.dir.directories + 1
          } else {
            logicalBytes += child.file.logicalBytes
            notableFiles += 1
          }
        }
        return {
          kind: 'dir',
          dir: {
            path,
            logicalBytes,
            allocatedBytes: logicalBytes,
            allocatedKnown: true,
            notableFiles,
            directories,
            foldedFiles: 0,
            foldedBytes: 0,
            ageBands: [
              { files: 0, bytes: 0 },
              { files: 0, bytes: 0 },
            ],
            unknownGaps: 0,
            estimated: false,
            children,
          },
        }
      }

      function refreshDirectory(directory: SyntheticDirectory): void {
        let logicalBytes = 0
        let notableFiles = 0
        let directories = 0
        for (const child of directory.children) {
          if (child.kind === 'dir') {
            refreshDirectory(child.dir)
            logicalBytes += child.dir.logicalBytes
            notableFiles += child.dir.notableFiles
            directories += child.dir.directories + 1
          } else {
            logicalBytes += child.file.logicalBytes
            notableFiles += 1
          }
        }
        directory.logicalBytes = logicalBytes
        directory.allocatedBytes = logicalBytes
        directory.notableFiles = notableFiles
        directory.directories = directories
      }

      const boundaryChildren = Array.from({ length: 320 }, (_, index) => {
        const path = `${boundaryPath}/item-${String(index).padStart(3, '0')}`
        const bytes = (320 - index) * megabyte
        if (index === 90) {
          return makeDirectory(path, [
            makeFile(nestedChildPath, bytes - megabyte),
          ])
        }
        return makeFile(path, bytes)
      })
      const boundary = makeDirectory(boundaryPath, boundaryChildren)
      const revealTarget = makeDirectory(revealPath, [
        makeFile(`${revealPath}/target-file.log`, 20 * 1024 * megabyte),
      ])
      const context = makeDirectory(contextPath, [
        makeFile(contextChildPath, 4 * megabyte),
      ])
      const tail = makeDirectory(tailPath, [makeFile(tailChildPath, 1)])

      type TreeWorkerMessage = {
        type?: string
        operation?: string
        filter?: string
        path?: string
        source?: { kind?: string; result?: { root?: SyntheticDirectory } }
        requestId?: number
        query?: { pageIndex?: number }
        value?: {
          parentPath?: string
          filter?: string
          rows?: Array<{
            path: string
            visible: boolean
            selectable: boolean
            deletionAuthorized: boolean
          }>
          total?: number
          from?: number
          to?: number
          pageIndex?: number
          pageCount?: number
          reveal?: { path?: string; visibleIndex?: number | null } | null
        }
      }

      let heldTreemapDeliver: (() => void) | null = null

      class InstrumentedWorker {
        private readonly inner: Worker
        private messageHandler:
          ((event: MessageEvent<unknown>) => void) | null = null
        private errorHandler: ((event: ErrorEvent) => void) | null = null
        private messageErrorHandler: (() => void) | null = null
        private initialized = false
        private readonly pageFilters = new Map<number, string>()

        constructor(scriptUrl: string | URL, options?: WorkerOptions) {
          this.inner = new nativeWorker(scriptUrl, options)
          this.inner.onmessage = (event) => {
            // SAFETY: result-worker responses are structured-cloned with known optional fields.
            const message = event.data as TreeWorkerMessage
            if (
              message.type === 'response' &&
              message.operation === 'treemap'
            ) {
              // SAFETY: the init script defines the control before any worker response.
              const control = (
                globalThis as typeof globalThis & {
                  __pangkasByteTreeE2e: TreeExplorerControl
                }
              ).__pangkasByteTreeE2e
              control.treemapResponses += 1
            }
            if (
              message.type === 'response' &&
              message.operation === 'page' &&
              message.requestId !== undefined &&
              message.value !== undefined
            ) {
              const requestedFilter = this.pageFilters.get(message.requestId)
              this.pageFilters.delete(message.requestId)
              if (requestedFilter === 'stale') {
                message.value.rows = []
                message.value.total = 0
                message.value.from = 0
                message.value.to = 0
                message.value.pageIndex = 0
                message.value.pageCount = 1
              }
            }
            if (
              message.type === 'response' &&
              message.value !== undefined &&
              (message.operation === 'treeChildren' ||
                message.operation === 'treeWindow')
            ) {
              const value = message.value
              if (value.filter === 'stale') {
                value.rows = []
                value.total = 0
                value.from = 0
                value.to = 0
                value.pageIndex = 0
                value.pageCount = 1
                value.reveal = null
              }
              const hidden = value.rows?.find((row) => row.path === hiddenPath)
              if (hidden !== undefined) {
                hidden.visible = false
                hidden.selectable = false
                hidden.deletionAuthorized = false
              }
            }
            this.messageHandler?.(event)
          }
          this.inner.onerror = (event) => this.errorHandler?.(event)
          this.inner.onmessageerror = () => this.messageErrorHandler?.()
        }

        set onmessage(
          handler: ((event: MessageEvent<unknown>) => void) | null,
        ) {
          this.messageHandler = handler
        }

        get onmessage(): ((event: MessageEvent<unknown>) => void) | null {
          return this.messageHandler
        }

        set onerror(handler: ((event: ErrorEvent) => void) | null) {
          this.errorHandler = handler
        }

        get onerror(): ((event: ErrorEvent) => void) | null {
          return this.errorHandler
        }

        set onmessageerror(handler: (() => void) | null) {
          this.messageErrorHandler = handler
        }

        get onmessageerror(): (() => void) | null {
          return this.messageErrorHandler
        }

        postMessage(
          message: TreeWorkerMessage,
          transferOrOptions?: Transferable[] | StructuredSerializeOptions,
        ): void {
          const transfer = Array.isArray(transferOrOptions)
            ? transferOrOptions
            : undefined
          const command = message
          if (
            !this.initialized &&
            command.type === 'initialize' &&
            command.source?.kind === 'decoded' &&
            command.source.result?.root !== undefined
          ) {
            this.initialized = true
            const root = command.source.result.root
            const npm = root.children.find(
              (child) =>
                child.kind === 'dir' && child.dir.path === '/Users/demo/.npm',
            )
            if (npm?.kind === 'dir') {
              npm.dir.children.push(boundary, revealTarget, context)
            }
            root.children.push(tail)
            refreshDirectory(root)
          }

          if (
            command.type === 'request' &&
            command.operation === 'page' &&
            command.requestId !== undefined &&
            command.filter !== undefined
          ) {
            this.pageFilters.set(command.requestId, command.filter)
          }

          if (command.type === 'request' && command.operation === 'treemap') {
            // SAFETY: the init script defines the control before any worker request.
            const control = (
              globalThis as typeof globalThis & {
                __pangkasByteTreeE2e: TreeExplorerControl
              }
            ).__pangkasByteTreeE2e
            if (control.holdNextTreemap) {
              control.holdNextTreemap = false
              control.heldTreemapPath = command.path ?? null
              heldTreemapDeliver = () =>
                this.inner.postMessage(message, transfer ?? [])
              return
            }
          }

          if (
            command.type === 'request' &&
            command.requestId !== undefined &&
            (command.operation === 'treeWindow' ||
              command.operation === 'treeChildren' ||
              command.operation === 'treeReveal' ||
              command.operation === 'treeSelection' ||
              command.operation === 'treeSelectionStatuses' ||
              command.operation === 'selectionView')
          ) {
            // SAFETY: the init script defines the control before any worker request.
            const control = (
              globalThis as typeof globalThis & {
                __pangkasByteTreeE2e: TreeExplorerControl
              }
            ).__pangkasByteTreeE2e
            if (
              control.failNextTreePage &&
              command.operation !== 'treeSelection' &&
              command.operation !== 'selectionView'
            ) {
              control.failNextTreePage = false
              window.setTimeout(() => {
                this.messageHandler?.(
                  new MessageEvent('message', {
                    data: {
                      type: 'failure',
                      requestId: command.requestId,
                      message: 'Synthetic Explorer page failure.',
                    },
                  }),
                )
              }, 20)
              return
            }
            if (command.operation === 'treeChildren') {
              control.counters.treeChildren += 1
            } else if (command.operation === 'treeReveal') {
              control.counters.treeReveal += 1
            } else if (command.operation === 'treeSelection') {
              control.counters.treeSelection += 1
            } else if (command.operation === 'treeSelectionStatuses') {
              control.counters.treeSelectionStatuses += 1
            } else if (command.operation === 'selectionView') {
              control.counters.selectionView += 1
            } else {
              control.counters.treeWindow += 1
            }
            const delay =
              (command.operation === 'treeWindow' ||
                command.operation === 'treeChildren') &&
              command.query?.pageIndex === 1
                ? 450
                : 0
            if (delay > 0) {
              window.setTimeout(
                () => this.inner.postMessage(message, transfer ?? []),
                delay,
              )
              return
            }
          }
          this.inner.postMessage(message, transfer ?? [])
        }

        terminate(): void {
          this.inner.terminate()
        }

        addEventListener(
          type: string,
          listener: EventListenerOrEventListenerObject | null,
          options?: boolean | AddEventListenerOptions,
        ): void {
          if (listener === null) return
          this.inner.addEventListener(type, listener, options)
        }

        removeEventListener(
          type: string,
          listener: EventListenerOrEventListenerObject | null,
          options?: boolean | EventListenerOptions,
        ): void {
          if (listener === null) return
          this.inner.removeEventListener(type, listener, options)
        }

        dispatchEvent(event: Event): boolean {
          return this.inner.dispatchEvent(event)
        }
      }

      const counters: TreeExplorerCounters = {
        treeChildren: 0,
        treeReveal: 0,
        treeSelection: 0,
        treeSelectionStatuses: 0,
        treeWindow: 0,
        selectionView: 0,
      }
      const control: TreeExplorerControl = {
        failNextTreePage: false,
        holdNextTreemap: false,
        heldTreemapPath: null,
        treemapResponses: 0,
        releaseTreemap: () => {
          const deliver = heldTreemapDeliver
          if (deliver === null) return
          heldTreemapDeliver = null
          control.heldTreemapPath = null
          deliver()
        },
        counters,
        resetCounters: () => {
          counters.treeChildren = 0
          counters.treeReveal = 0
          counters.treeSelection = 0
          counters.treeSelectionStatuses = 0
          counters.treeWindow = 0
          counters.selectionView = 0
        },
        snapshotCounters: () => ({ ...counters }),
      }
      Object.defineProperty(globalThis, '__pangkasByteTreeE2e', {
        value: control,
        configurable: true,
      })
      // SAFETY: the instrumented worker implements the Worker interface members.
      globalThis.Worker = InstrumentedWorker
    },
    fixture,
  )
}

export function treeRow(page: Page, path: string) {
  return page.locator(`tr[data-tree-path="${path}"]`)
}
