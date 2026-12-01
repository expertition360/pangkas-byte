import { describe, expect, it } from 'vitest'
import { emptyResultSelection, includeResultPath } from './result-model'
import {
  mergeSelectionOutcomes,
  resolveGateway,
  scanPreservePrefixes,
} from './gateway'

describe('scan preserve policy', () => {
  const info = {
    homePath: '/Users/demo',
    platform: 'darwin' as const,
    nowEpochSecs: 1_700_000_000,
  }

  it('retains every file only for a selected folder scan', () => {
    const target = '/Users/demo/Projects/example'

    expect(scanPreservePrefixes(info, target, true)).toContain(target)
    expect(scanPreservePrefixes(info, target, false)).not.toContain(target)
  })

  it('includes home category prefixes when scanning POSIX root', () => {
    const prefixes = scanPreservePrefixes(info, '/', false)

    expect(prefixes).toContain('/Users/demo/.npm')
  })
})

describe('web scan gateway', () => {
  it('returns partial unauthorized results when a scan is cancelled', async () => {
    const gateway = await resolveGateway()
    expect(gateway.kind).toBe('web')

    const pending = gateway.scan({
      target: '/Users/demo',
      staleDays: 90,
      largeMb: 100,
      retainAllFiles: false,
    })
    await expect(gateway.cancel()).resolves.toBe(true)

    const source = await pending
    expect(source.kind).toBe('decoded')
    if (source.kind !== 'decoded') return
    expect(source.result.cancelled).toBe(true)
    expect(source.result.scanId).toBeNull()
    expect(source.result.entriesSeen).toBeLessThan(412_908)
  })

  it('executes compact selections in bounded review windows', async () => {
    const gateway = await resolveGateway()
    const source = await gateway.scan({
      target: '/Users/demo',
      staleDays: 90,
      largeMb: 100,
      retainAllFiles: false,
    })
    if (source.kind !== 'decoded' || source.result.scanId === null) return

    const outcome = await gateway.executeSelection({
      scanId: source.result.scanId,
      selection: includeResultPath(emptyResultSelection(), '/Users/demo/.npm'),
      mode: 'trash',
    })

    expect(outcome.requested).toBe(1)
    expect(outcome.moved).toBe(1)
    expect(outcome.failures).toEqual([])
  })

  it('blocks protected paths and validates stored verdicts rather than caller receipts for permanent cleanup', async () => {
    const gateway = await resolveGateway()
    const source = await gateway.scan({
      target: '/Users/demo',
      staleDays: 90,
      largeMb: 100,
      retainAllFiles: false,
    })
    if (source.kind !== 'decoded' || source.result.scanId === null) return

    // Protected personal paths are never authorized for cleanup, even to Trash.
    await expect(
      gateway.executeBatch({
        scanId: source.result.scanId,
        mode: 'trash',
        items: [
          {
            path: '/Users/demo/Documents/thesis-backup.zip',
            name: 'thesis-backup.zip',
            kind: 'file',
            deletionAuthorized: true,
            logicalBytes: 10,
            modifiedTime: 1_700_000_000,
            receipt: {
              verdict: 'safe',
              score: 100,
              flags: { large: false, stale: false },
              signals: [],
              vetoes: [],
              ownerProcessNames: [],
            },
            categoryLabel: null,
            costLine: null,
            vetoes: [],
            ownerProcessNames: [],
          },
        ],
      }),
    ).rejects.toThrow(/not authorized/)

    // Unprotected Review-first items reject permanent deletion even with a forged safe receipt.
    await expect(
      gateway.executeBatch({
        scanId: source.result.scanId,
        mode: 'permanent',
        items: [
          {
            path: '/Users/demo/Downloads/old-installers',
            name: 'old-installers',
            kind: 'file',
            deletionAuthorized: true,
            logicalBytes: 10,
            modifiedTime: 1_700_000_000,
            receipt: {
              verdict: 'safe',
              score: 100,
              flags: { large: false, stale: false },
              signals: [],
              vetoes: [],
              ownerProcessNames: [],
            },
            categoryLabel: null,
            costLine: null,
            vetoes: [],
            ownerProcessNames: [],
          },
        ],
      }),
    ).rejects.toThrow(/permanent cleanup is not allowed/)

    // Empty selection must also fail without burning the capability.
    await expect(
      gateway.executeSelection({
        scanId: source.result.scanId,
        selection: emptyResultSelection(),
        mode: 'trash',
      }),
    ).rejects.toThrow(/at least one item/)

    const validOutcome = await gateway.executeSelection({
      scanId: source.result.scanId,
      selection: includeResultPath(
        emptyResultSelection(),
        '/Users/demo/Library/Developer/Xcode/DerivedData',
      ),
      mode: 'trash',
    })
    expect(validOutcome.moved).toBe(1)
  })

  it('retries group failures from the current scan and rejects stale groups', async () => {
    const gateway = await resolveGateway()
    const options = {
      target: '/Users/demo',
      staleDays: 90,
      largeMb: 100,
      retainAllFiles: false,
    } as const
    const firstSource = await gateway.scan(options)
    if (firstSource.kind !== 'decoded' || firstSource.result.scanId === null)
      return

    const failedPath = '/Users/demo/Downloads/old-installers'
    const firstFailure = await gateway.executeSelection({
      scanId: firstSource.result.scanId,
      selection: includeResultPath(emptyResultSelection(), failedPath),
      mode: 'trash',
    })
    expect(firstFailure).toMatchObject({
      moved: 0,
      failureCount: 1,
      retryableFailures: 1,
    })

    const secondSource = await gateway.scan(options)
    await expect(
      gateway.retryFailed({
        scanId: firstSource.result.scanId,
        groupId: firstFailure.groupId,
      }),
    ).rejects.toThrow('current scan authority is stale')
    if (secondSource.kind !== 'decoded' || secondSource.result.scanId === null)
      return

    const secondFailure = await gateway.executeSelection({
      scanId: secondSource.result.scanId,
      selection: includeResultPath(emptyResultSelection(), failedPath),
      mode: 'trash',
    })
    const retry = await gateway.retryFailed({
      scanId: secondSource.result.scanId,
      groupId: secondFailure.groupId,
    })
    expect(retry).toMatchObject({
      requested: 1,
      processed: 1,
      moved: 1,
      failureCount: 0,
      retryableFailures: 0,
      failures: [],
    })
    await expect(
      gateway.retryFailed({
        scanId: secondSource.result.scanId,
        groupId: secondFailure.groupId,
      }),
    ).rejects.toThrow('no retryable failures remain')
  })

  it('merges cleanup totals while bounding failure and skip details', () => {
    const detail = (prefix: string, count: number) =>
      Array.from({ length: count }, (_, index) => ({
        path: `/${prefix}-${index}`,
        reason: 'test',
      }))
    const current = {
      requested: 150,
      processed: 100,
      moved: 90,
      bytesAffected: 90,
      failures: detail('failure-a', 100),
      failureCount: 100,
      retryableFailures: 80,
      skipped: detail('skipped-a', 100),
      skippedCount: 100,
      groupId: 'selection-1',
      incomplete: false,
      incompleteReason: null,
      warning: null,
    }
    const next = {
      ...current,
      requested: 150,
      processed: 50,
      moved: 40,
      bytesAffected: 40,
      failures: detail('failure-b', 100),
      failureCount: 100,
      retryableFailures: 20,
      skipped: detail('skipped-b', 100),
      skippedCount: 100,
      incomplete: true,
      incompleteReason: 'stopped after the second window',
      warning: null,
    }

    const merged = mergeSelectionOutcomes(current, next)

    expect(merged).toMatchObject({
      requested: 150,
      processed: 150,
      moved: 130,
      bytesAffected: 130,
      failureCount: 200,
      retryableFailures: 100,
      skippedCount: 200,
      incomplete: true,
      incompleteReason: 'stopped after the second window',
    })
    expect(merged.failures).toHaveLength(100)
    expect(merged.skipped).toHaveLength(100)
  })
})
