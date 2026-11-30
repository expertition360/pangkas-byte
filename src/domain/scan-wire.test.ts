import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { decodeScanResult, type TreeNode } from './scan-wire'

// jsdom rewrites import.meta.url, so anchor to the repo working directory.
const fixturePath = join(
  process.cwd(),
  'src-tauri/fixtures/sample-scan.bincode',
)
const bytes = new Uint8Array(readFileSync(fixturePath))

class BincodeWriter {
  readonly values: number[] = []

  u8(value: number): void {
    this.values.push(value)
  }

  u32(value: number): void {
    for (let shift = 0; shift < 32; shift += 8) {
      this.values.push((value >>> shift) & 0xff)
    }
  }

  u64(value: number): void {
    let remaining = BigInt(value)
    for (let index = 0; index < 8; index++) {
      this.values.push(Number(remaining & 0xffn))
      remaining >>= 8n
    }
  }

  string(value: string): void {
    const encoded = new TextEncoder().encode(value)
    this.u64(encoded.byteLength)
    this.values.push(...encoded)
  }

  optionString(value: string | null): void {
    if (value === null) {
      this.u8(0)
      return
    }
    this.u8(1)
    this.string(value)
  }

  bytes(): Uint8Array {
    return Uint8Array.from(this.values)
  }
}

function writeDirectoryHeader(
  writer: BincodeWriter,
  path: string,
  childCount: number,
  allocatedKnown = 1,
): void {
  writer.string(path)
  writer.u64(0)
  writer.u64(0)
  writer.u8(allocatedKnown)
  writer.u64(0)
  writer.u64(childCount)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.u8(0)
  writer.u64(childCount)
}

function finishScan(writer: BincodeWriter, cancelled = 0): Uint8Array {
  writer.u8(cancelled)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.u64(0)
  writer.optionString(null)
  return writer.bytes()
}

describe('scan wire decoder', () => {
  const decoded = decodeScanResult(bytes)

  it('decodes the root directory rollup', () => {
    expect(decoded.cancelled).toBe(false)
    expect(decoded.entriesSeen).toBe(7)
    expect(decoded.policySkips).toBe(0)
    expect(decoded.durationMs).toBe(42)
    expect(decoded.gapOverflow).toBe(0)
    expect(decoded.scanId).toBe('scan-fixture-v1')
    expect(decoded.root.path).toBe('/Users/demo')
    expect(decoded.root.logicalBytes).toBe(1_536)
    expect(decoded.root.allocatedKnown).toBe(true)
    expect(decoded.root.notableFiles).toBe(1)
    expect(decoded.root.directories).toBe(1)
    expect(decoded.root.unknownGaps).toBe(1)
  })

  it('crosses the notable big.bin file with dedupe flags', () => {
    const child = decoded.root.children.find(
      (node): node is Extract<TreeNode, { kind: 'file' }> =>
        node.kind === 'file' && node.file.path === '/Users/demo/big.bin',
    )
    expect(child).toBeDefined()
    if (child?.kind !== 'file') return
    expect(child.file.logicalBytes).toBe(1_024)
    expect(child.file.countsTowardUnique).toBe(true)
    expect(child.file.duplicateLink).toBe(false)
    expect(child.file.modifiedTime).toBe(1_699_999_000)
  })

  it('recurses into the folded .cache directory', () => {
    const cache = decoded.root.children.find(
      (node): node is Extract<TreeNode, { kind: 'dir' }> =>
        node.kind === 'dir' && node.dir.path === '/Users/demo/.cache',
    )
    expect(cache).toBeDefined()
    if (cache?.kind !== 'dir') return
    expect(cache.dir.foldedFiles).toBe(1)
    expect(cache.dir.foldedBytes).toBe(512)
    expect(cache.dir.ageBands[0]).toEqual({ files: 1, bytes: 512 })
    expect(cache.dir.ageBands[1]).toEqual({ files: 0, bytes: 0 })

    const tiny = cache.dir.children[0]
    expect(tiny.kind).toBe('file')
    if (tiny.kind === 'file') {
      expect(tiny.file.path).toBe('/Users/demo/.cache/tiny.json')
      expect(tiny.file.allocatedBytes).toBe(512)
    }
  })

  it('maps gap statuses back to their tags', () => {
    expect(decoded.gaps).toHaveLength(1)
    expect(decoded.gaps[0]?.path).toBe('/Users/demo/.Trash')
    expect(decoded.gaps[0]?.status).toBe('skipped')
  })

  it('rejects truncated payloads loudly', () => {
    const cut = bytes.subarray(0, bytes.byteLength - 3)
    expect(() => decodeScanResult(cut)).toThrow(/overrun/)
  })

  it('rejects malformed UTF-8 strings', () => {
    const invalid = new BincodeWriter()
    invalid.u64(2)
    invalid.values.push(0xc3, 0x28)

    expect(() => decodeScanResult(invalid.bytes())).toThrow(
      /invalid UTF-8 string/,
    )
  })

  it('decodes nullable scan authority and rejects an invalid final option', () => {
    const none = new BincodeWriter()
    writeDirectoryHeader(none, '/', 0)
    expect(decodeScanResult(finishScan(none)).scanId).toBeNull()

    const some = new BincodeWriter()
    writeDirectoryHeader(some, '/', 0)
    some.u8(0)
    some.u64(0)
    some.u64(0)
    some.u64(0)
    some.u64(0)
    some.u64(0)
    some.optionString('scan-test')
    expect(decodeScanResult(some.bytes()).scanId).toBe('scan-test')

    const invalid = new BincodeWriter()
    writeDirectoryHeader(invalid, '/', 0)
    invalid.u8(0)
    invalid.u64(0)
    invalid.u64(0)
    invalid.u64(0)
    invalid.u64(0)
    invalid.u64(0)
    invalid.u8(2)
    expect(() => decodeScanResult(invalid.bytes())).toThrow(
      /invalid option discriminant 2/,
    )
  })

  it('rejects bool and option discriminants other than zero or one', () => {
    const invalidBool = new BincodeWriter()
    writeDirectoryHeader(invalidBool, '/', 0)
    expect(() => decodeScanResult(finishScan(invalidBool, 2))).toThrow(
      /invalid bool discriminant 2/,
    )

    const invalidOption = new BincodeWriter()
    writeDirectoryHeader(invalidOption, '/', 1)
    invalidOption.u32(1)
    invalidOption.string('/file')
    invalidOption.u64(1)
    invalidOption.u8(2)
    expect(() => decodeScanResult(invalidOption.bytes())).toThrow(
      /invalid option discriminant 2/,
    )
  })

  it('decodes a directory chain without using the JavaScript call stack', () => {
    const depth = 12_000
    const writer = new BincodeWriter()
    for (let level = 0; level < depth; level++) {
      if (level > 0) writer.u32(0)
      writeDirectoryHeader(
        writer,
        `/root/${level}`,
        level === depth - 1 ? 0 : 1,
      )
    }

    const decoded = decodeScanResult(finishScan(writer))
    let cursor = decoded.root
    let decodedDepth = 1
    while (cursor.children[0]?.kind === 'dir') {
      cursor = cursor.children[0].dir
      decodedDepth += 1
    }
    expect(decodedDepth).toBe(depth)
    expect(cursor.path).toBe(`/root/${depth - 1}`)
  })

  it('rejects inflated vector lengths that exceed remaining buffer capacity', () => {
    const writer = new BincodeWriter()
    writeDirectoryHeader(writer, '/root', 1_000_000)

    expect(() => decodeScanResult(writer.bytes())).toThrow(/exceeds remaining/)
  })

  it('rejects directory nesting deeper than the safety limit', () => {
    const depth = 16_386
    const writer = new BincodeWriter()
    for (let level = 0; level < depth; level++) {
      if (level > 0) writer.u32(0)
      writeDirectoryHeader(
        writer,
        `/root/${level}`,
        level === depth - 1 ? 0 : 1,
      )
    }

    expect(() => decodeScanResult(finishScan(writer))).toThrow(
      /exceeds 16384 levels/,
    )
  })
})
