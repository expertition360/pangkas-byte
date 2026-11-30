import { describe, expect, it } from 'vitest'
import { formatBytes } from './format-bytes'

describe('formatBytes', () => {
  it('formats zero, bytes, KB, MB, GB, TB, and PB cleanly', () => {
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(512)).toBe('512 B')
    expect(formatBytes(1_024)).toBe('1 KB')
    expect(formatBytes(1_024 ** 2)).toBe('1 MB')
    expect(formatBytes(1_024 ** 3)).toBe('1.0 GB')
    expect(formatBytes(1_024 ** 4)).toBe('1.0 TB')
    expect(formatBytes(1_024 ** 5)).toBe('1.0 PB')
  })

  it('promotes boundary values instead of rendering 1024 of the smaller unit', () => {
    expect(formatBytes(1_024 ** 2 - 1)).toBe('1 MB')
    expect(formatBytes(1_024 ** 3 - 1)).toBe('1.0 GB')
  })

  it('preserves negative signs and guards non-finite values', () => {
    expect(formatBytes(-2_048)).toBe('-2 KB')
    expect(formatBytes(Number.NaN)).toBe('0 B')
    expect(formatBytes(Number.POSITIVE_INFINITY)).toBe('0 B')
  })
})
