/**
 * Binary wire decoder for the Pangkas Byte scan result.
 *
 * The Rust command layer encodes `ScanResult` with bincode 1.x defaults:
 * little-endian fixed-width integers, u64 length prefixes for strings and
 * vectors, one-byte Option discriminants, and externally-tagged enums as a
 * u32 variant index (Dir = 0, File = 1). This decoder mirrors that layout
 * exactly; the Rust fixture test (`dump_wire_fixture`) is the cross-language
 * receipt that both sides agree.
 *
 * Decoded objects use camelCase keys so UI code stays idiomatic; the wire
 * itself is positional and carries no field names.
 */

export interface AgeBand {
  files: number
  bytes: number
}

export interface FileNode {
  path: string
  logicalBytes: number
  allocatedBytes: number | null
  modifiedTime: number
  isSymlink: boolean
  duplicateLink: boolean
  countsTowardUnique: boolean
}

export interface DirNode {
  path: string
  logicalBytes: number
  allocatedBytes: number
  allocatedKnown: boolean
  notableFiles: number
  directories: number
  foldedFiles: number
  foldedBytes: number
  ageBands: [AgeBand, AgeBand]
  unknownGaps: number
  estimated: boolean
  children: TreeNode[]
}

export type TreeNode =
  { kind: 'dir'; dir: DirNode } | { kind: 'file'; file: FileNode }

export interface Gap {
  path: string
  status: 'permission_denied' | 'error' | 'skipped'
}

export interface ScanResult {
  root: DirNode
  cancelled: boolean
  entriesSeen: number
  policySkips: number
  durationMs: number
  gaps: Gap[]
  gapOverflow: number
  /** Opaque backend capability. Null means this result cannot authorize cleanup. */
  scanId: string | null
}

const utf8Decoder = new TextDecoder('utf-8', { fatal: true })
const MAX_WIRE_TREE_DEPTH = 16_384
const MIN_GAP_WIRE_BYTES = 12
const MIN_TREE_NODE_WIRE_BYTES = 4

class BincodeReader {
  private view: DataView
  private offset = 0

  constructor(private readonly bytes: Uint8Array) {
    // Buffer() view over the exact bytes; no copy surprises.
    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  }

  remaining(): number {
    return this.view.byteLength - this.offset
  }

  private take(n: number): void {
    if (this.offset + n > this.view.byteLength) {
      throw new Error(
        `bincode decode overrun: need ${n} bytes at offset ${this.offset}, have ${this.view.byteLength}`,
      )
    }
    this.offset += n
  }

  u8(): number {
    this.take(1)
    return this.view.getUint8(this.offset - 1)
  }

  bool(): boolean {
    const value = this.u8()
    if (value === 0) return false
    if (value === 1) return true
    throw new Error(`bincode decode: invalid bool discriminant ${value}`)
  }

  u32(): number {
    this.take(4)
    return this.view.getUint32(this.offset - 4, true)
  }

  /// 64-bit integers arrive as BigInt; disk totals stay far below 2^53, so
  /// narrowing to Number keeps call sites clean without losing precision.
  private bigInt(): bigint {
    this.take(8)
    return this.view.getBigInt64(this.offset - 8, true)
  }

  private bigUint(): bigint {
    this.take(8)
    return this.view.getBigUint64(this.offset - 8, true)
  }

  i64(): number {
    const value = this.bigInt()
    if (value < Number.MIN_SAFE_INTEGER || value > Number.MAX_SAFE_INTEGER) {
      throw new Error(`bincode decode: i64 ${value} exceeds Number range`)
    }
    return Number(value)
  }

  u64(): number {
    const value = this.bigUint()
    if (value > Number.MAX_SAFE_INTEGER) {
      throw new Error(`bincode decode: u64 ${value} exceeds Number range`)
    }
    return Number(value)
  }

  string(): string {
    const len = this.u64()
    this.take(len)
    try {
      return utf8Decoder.decode(
        this.bytes.subarray(this.offset - len, this.offset),
      )
    } catch {
      throw new Error('bincode decode: invalid UTF-8 string')
    }
  }

  vec<T>(item: () => T, minElementBytes = 1): T[] {
    const len = this.u64()
    const maxItems = Math.floor(this.remaining() / Math.max(1, minElementBytes))
    if (len > maxItems) {
      throw new Error(
        `bincode decode: vec length ${len} exceeds remaining buffer capacity (${maxItems})`,
      )
    }
    const out: T[] = []
    for (let i = 0; i < len; i++) out.push(item())
    return out
  }

  option<T>(item: () => T): T | null {
    const discriminant = this.u8()
    if (discriminant === 0) return null
    if (discriminant === 1) return item()
    throw new Error(
      `bincode decode: invalid option discriminant ${discriminant}`,
    )
  }

  finish(): void {
    if (this.offset !== this.view.byteLength) {
      throw new Error(
        `bincode decode: ${this.view.byteLength - this.offset} trailing bytes remain`,
      )
    }
  }
}

function decodeAgeBand(r: BincodeReader): AgeBand {
  return { files: r.u64(), bytes: r.u64() }
}

function decodeFileNode(r: BincodeReader): FileNode {
  const path = r.string()
  const logicalBytes = r.u64()
  const allocatedBytes = r.option(() => r.u64())
  const modifiedTime = r.i64()
  const isSymlink = r.bool()
  const duplicateLink = r.bool()
  const countsTowardUnique = r.bool()
  return {
    path,
    logicalBytes,
    allocatedBytes,
    modifiedTime,
    isSymlink,
    duplicateLink,
    countsTowardUnique,
  }
}

function decodeGap(r: BincodeReader): Gap {
  const path = r.string()
  const status = r.u32()
  const statuses: Gap['status'][] = ['permission_denied', 'error', 'skipped']
  const mapped = statuses[status]
  if (mapped === undefined)
    throw new Error(`bincode decode: unknown gap status ${status}`)
  return { path, status: mapped }
}

interface DirectoryFrame {
  dir: DirNode
  remainingChildren: number
}

function decodeDirectoryFrame(r: BincodeReader): DirectoryFrame {
  const path = r.string()
  const logicalBytes = r.u64()
  const allocatedBytes = r.u64()
  const allocatedKnown = r.bool()
  const notableFiles = r.u64()
  const directories = r.u64()
  const foldedFiles = r.u64()
  const foldedBytes = r.u64()
  const band0 = decodeAgeBand(r)
  const band1 = decodeAgeBand(r)
  const unknownGaps = r.u64()
  const estimated = r.bool()
  const remainingChildren = r.u64()
  const maxChildren = Math.floor(r.remaining() / MIN_TREE_NODE_WIRE_BYTES)
  if (remainingChildren > maxChildren) {
    throw new Error(
      `bincode decode: children length ${remainingChildren} exceeds remaining buffer capacity (${maxChildren})`,
    )
  }
  return {
    dir: {
      path,
      logicalBytes,
      allocatedBytes,
      allocatedKnown,
      notableFiles,
      directories,
      foldedFiles,
      foldedBytes,
      ageBands: [band0, band1],
      unknownGaps,
      estimated,
      children: [],
    },
    remainingChildren,
  }
}

function decodeDirNode(r: BincodeReader): DirNode {
  const root = decodeDirectoryFrame(r)
  const stack: DirectoryFrame[] = [root]

  while (stack.length > 0) {
    const frame = stack.at(-1)
    if (frame === undefined) break
    if (frame.remainingChildren === 0) {
      stack.pop()
      continue
    }

    frame.remainingChildren -= 1
    const variant = r.u32()
    if (variant === 1) {
      frame.dir.children.push({ kind: 'file', file: decodeFileNode(r) })
      continue
    }
    if (variant !== 0) {
      throw new Error(`bincode decode: unknown tree node variant ${variant}`)
    }

    const child = decodeDirectoryFrame(r)
    frame.dir.children.push({ kind: 'dir', dir: child.dir })
    if (child.remainingChildren > 0) {
      if (stack.length >= MAX_WIRE_TREE_DEPTH) {
        throw new Error(
          `bincode decode: directory nesting exceeds ${MAX_WIRE_TREE_DEPTH} levels`,
        )
      }
      stack.push(child)
    }
  }

  return root.dir
}

export function decodeScanResult(bytes: Uint8Array): ScanResult {
  const r = new BincodeReader(bytes)
  const root = decodeDirNode(r)
  const cancelled = r.bool()
  const entriesSeen = r.u64()
  const policySkips = r.u64()
  const durationMs = r.u64()
  const gaps = r.vec(() => decodeGap(r), MIN_GAP_WIRE_BYTES)
  const gapOverflow = r.u64()
  const scanId = r.option(() => r.string())
  r.finish()
  return {
    root,
    cancelled,
    entriesSeen,
    policySkips,
    durationMs,
    gaps,
    gapOverflow,
    scanId,
  }
}
