import { describe, expect, it } from 'vitest'
import { cleanupFailureReceipt, type CleanupReceipt } from './cleanup-receipt'

function confirmedReceipt(): CleanupReceipt {
  return {
    moved: 2,
    bytes: 1_024,
    failures: [],
    failureCount: 0,
    retryableFailures: 0,
    skipped: [],
    skippedCount: 0,
    mode: 'trash',
    attempted: 3,
    processed: 2,
    groupId: 'cleanup-group',
    outcome: 'confirmed',
    incomplete: false,
    incompleteReason: null,
    warning: null,
    retryUnavailableReason: null,
    restoreState: 'idle',
    restoreCount: null,
    restoreError: null,
  }
}

describe('cleanupFailureReceipt', () => {
  it('records a blocked cleanup as a confirmed zero-mutation receipt', () => {
    const receipt = cleanupFailureReceipt({
      mode: 'trash',
      attempted: 4,
      message: 'fresh complete results are required',
      outcome: 'blocked',
    })

    expect(receipt).toMatchObject({
      attempted: 4,
      processed: 0,
      moved: 0,
      outcome: 'blocked',
      incomplete: true,
      incompleteReason:
        'Cleanup did not start: fresh complete results are required',
    })
  })

  it('does not claim that an unconfirmed cleanup moved zero items', () => {
    const receipt = cleanupFailureReceipt({
      mode: 'permanent',
      attempted: 1,
      message: 'desktop command disconnected',
      outcome: 'unconfirmed',
    })

    expect(receipt.outcome).toBe('unconfirmed')
    expect(receipt.incompleteReason).toContain('could not be confirmed')
    expect(receipt.incompleteReason).toContain('desktop command disconnected')
  })

  it('preserves known results when a retry outcome is unconfirmed', () => {
    const receipt = cleanupFailureReceipt({
      mode: 'trash',
      attempted: 3,
      message: 'retry transport closed',
      outcome: 'unconfirmed',
      previous: confirmedReceipt(),
      retry: true,
    })

    expect(receipt).toMatchObject({
      moved: 2,
      bytes: 1_024,
      attempted: 3,
      processed: 2,
      groupId: 'cleanup-group',
      outcome: 'unconfirmed',
      retryUnavailableReason: 'Retry unavailable: retry transport closed',
    })
  })
})
