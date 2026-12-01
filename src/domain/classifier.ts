/**
 * The verdict classifier: "the score proposes, vetoes dispose."
 *
 * Consumes decoded scan results and produces per-item verdicts with full
 * receipts. Pure functions throughout — the same tree, pack, and clock must
 * always produce identical verdicts.
 */

import type { Category, RulePack } from './rule-pack'
import type { DirNode } from './scan-wire'

export type Verdict = 'safe' | 'review'

export interface Flags {
  large: boolean
  stale: boolean
}

export interface SignalContribution {
  id: string
  label: string
  points: number
  /** Human-readable measurement behind the points ("428 days"). */
  detail: string
}

export interface Receipt {
  verdict: Verdict
  score: number
  flags: Flags
  signals: SignalContribution[]
  vetoes: string[]
  category?: { id: string; label: string; rating: string }
  /** Owning process names from the matched category (batch-time probe). */
  ownerProcessNames: ReadonlyArray<string>
}

export interface ClassifiedItem {
  path: string
  name: string
  kind: 'file' | 'dir'
  logicalBytes: number
  modifiedTime: number | null
  receipt: Receipt
}

export interface ClassifyContext {
  homePath: string
  platform: 'darwin' | 'linux' | 'win32'
  nowEpochSecs: number
  staleSecs: number
  largeBytes: number
  /** Optional process names currently running (for live owner-running veto). */
  runningProcessNames?: ReadonlyArray<string> | undefined
}

const DAY_SECS = 86_400

interface ParsedSegments {
  segments: string[]
  hasParentTraversal: boolean
}

/**
 * Split a path into lexically normalized segments (resolving `.` and `..`,
 * stripping Windows `\\?\` / `\\?\UNC\` extended prefixes) and report whether
 * raw `..` traversal appeared in the input.
 */
function parsePathSegments(
  rawPath: string,
  caseFold: boolean,
  stripWindowsPrefix = false,
): ParsedSegments {
  let unified = rawPath.replaceAll('\\', '/')
  if (stripWindowsPrefix) {
    if (unified.startsWith('//?/UNC/') || unified.startsWith('//?/unc/')) {
      unified = unified.slice(8)
    } else if (unified.startsWith('//?/')) {
      unified = unified.slice(4)
    }
  }
  const rawParts = unified.split('/')
  const segments: string[] = []
  let hasParentTraversal = false
  for (const part of rawParts) {
    if (part.length === 0 || part === '.') continue
    if (part === '..') {
      hasParentTraversal = true
      if (segments.length > 0 && !/^[a-z]:$/i.test(segments[0])) {
        segments.pop()
      } else if (segments.length > 1) {
        segments.pop()
      }
      continue
    }
    segments.push(caseFold ? part.toLowerCase() : part)
  }
  return { segments, hasParentTraversal }
}

function segmentsOf(absolutePath: string, caseFold: boolean): string[] {
  return parsePathSegments(absolutePath, caseFold, true).segments
}

function systemComparableSegments(
  absoluteSegments: ReadonlyArray<string>,
  platform: ClassifyContext['platform'],
): ReadonlyArray<string> {
  if (
    platform === 'win32' &&
    absoluteSegments.length > 0 &&
    /^[a-z]:$/i.test(absoluteSegments[0])
  ) {
    return absoluteSegments.slice(1)
  }
  return absoluteSegments
}

interface CompiledRulePack {
  readonly categories: ReadonlyArray<{
    readonly category: Category
    readonly prefixes: ReadonlyArray<ReadonlyArray<string>>
    readonly systemPrefixes: ReadonlyArray<ReadonlyArray<string>>
  }>
  readonly tempCacheAbsoluteLower: ReadonlyArray<ReadonlyArray<string>>
  readonly tempCacheHomeLower: ReadonlyArray<ReadonlyArray<string>>
  readonly protectedSystemLower: ReadonlyArray<ReadonlyArray<string>>
  readonly protectedSystemExact: ReadonlyArray<ReadonlyArray<string>>
  readonly protectedWindowsSystemLower: ReadonlyArray<ReadonlyArray<string>>
  readonly protectedHomeLower: ReadonlyArray<ReadonlyArray<string>>
  readonly protectedHomeExact: ReadonlyArray<ReadonlyArray<string>>
  readonly cloudSyncLower: ReadonlyArray<ReadonlyArray<string>>
  readonly extensions: ReadonlySet<string>
}

const compiledRulePackCache = new WeakMap<RulePack, CompiledRulePack>()

function compileRulePack(pack: RulePack): CompiledRulePack {
  const cached = compiledRulePackCache.get(pack)
  if (cached !== undefined) return cached
  const compiled: CompiledRulePack = {
    categories: pack.categories.map((category) => ({
      category,
      prefixes: category.homeRelativePaths
        .map((rawPath) => segmentsOf(rawPath, true))
        .filter((prefix) => prefix.length > 0),
      systemPrefixes: (category.systemAbsolutePaths ?? [])
        .map((rawPath) => segmentsOf(rawPath, true))
        .filter((prefix) => prefix.length > 0),
    })),
    tempCacheAbsoluteLower: (pack.tempCacheAbsolute ?? [])
      .map((zone) => segmentsOf(zone, true))
      .filter((segments) => segments.length > 0),
    tempCacheHomeLower: (pack.tempCacheHomeRelative ?? [])
      .map((zone) => segmentsOf(zone, true))
      .filter((segments) => segments.length > 0),
    protectedSystemLower: pack.protectedSystemAbsolute
      .map((zone) => segmentsOf(zone, true))
      .filter((segments) => segments.length > 0),
    protectedSystemExact: pack.protectedSystemAbsolute
      .map((zone) => segmentsOf(zone, false))
      .filter((segments) => segments.length > 0),
    protectedWindowsSystemLower: (
      pack.protectedWindowsSystemAbsolute ?? pack.protectedSystemAbsolute
    )
      .map((zone) => segmentsOf(zone, true))
      .filter((segments) => segments.length > 0),
    protectedHomeLower: pack.protectedHomeRelative
      .map((zone) => segmentsOf(zone, true))
      .filter((segments) => segments.length > 0),
    protectedHomeExact: pack.protectedHomeRelative
      .map((zone) => segmentsOf(zone, false))
      .filter((segments) => segments.length > 0),
    cloudSyncLower: pack.cloudSyncPrefixes
      .map((prefix) => segmentsOf(prefix, true))
      .filter((segments) => segments.length > 0),
    extensions: new Set(
      pack.extensionFamilies.map((extension) => extension.toLowerCase()),
    ),
  }
  compiledRulePackCache.set(pack, compiled)
  return compiled
}

interface HomeRelative {
  segments: string[]
  isUnderHome: boolean
}

function homeRelativeSegments(
  absoluteSegments: ReadonlyArray<string>,
  homePath: string,
  caseFold: boolean,
): HomeRelative {
  const homeSegments = segmentsOf(homePath, caseFold)
  if (
    homeSegments.length === 0 ||
    absoluteSegments.length < homeSegments.length
  ) {
    return { segments: [], isUnderHome: false }
  }
  for (let i = 0; i < homeSegments.length; i++) {
    if (absoluteSegments[i] !== homeSegments[i]) {
      return { segments: [], isUnderHome: false }
    }
  }
  return {
    segments: absoluteSegments.slice(homeSegments.length),
    isUnderHome: true,
  }
}

function startsWithSegments(
  segments: ReadonlyArray<string>,
  prefix: ReadonlyArray<string>,
): boolean {
  if (prefix.length === 0 || segments.length < prefix.length) return false
  return prefix.every((segment, i) => segments[i] === segment)
}

function isStrictSegmentPrefix(
  prefix: ReadonlyArray<string>,
  full: ReadonlyArray<string>,
): boolean {
  return (
    prefix.length > 0 &&
    prefix.length < full.length &&
    startsWithSegments(full, prefix)
  )
}

function matchesCloudSegment(segmentLower: string, target: string): boolean {
  if (segmentLower === target) return true
  if (target === 'onedrive' && segmentLower.startsWith('onedrive - ')) {
    return true
  }
  if (target === 'dropbox' && segmentLower.startsWith('dropbox (')) {
    return true
  }
  return false
}

function startsWithCloudSegments(
  segmentsLower: ReadonlyArray<string>,
  prefixLower: ReadonlyArray<string>,
): boolean {
  if (prefixLower.length === 0 || segmentsLower.length < prefixLower.length) {
    return false
  }
  return prefixLower.every((target, index) =>
    matchesCloudSegment(segmentsLower[index], target),
  )
}

/** Does `hayLower` contain `needleLower` as consecutive segments? */
function containsCloudRun(
  hayLower: ReadonlyArray<string>,
  needleLower: ReadonlyArray<string>,
): boolean {
  if (hayLower.length < needleLower.length || needleLower.length === 0) {
    return false
  }
  for (let start = 0; start <= hayLower.length - needleLower.length; start++) {
    let ok = true
    for (let j = 0; j < needleLower.length; j++) {
      if (!matchesCloudSegment(hayLower[start + j], needleLower[j])) {
        ok = false
        break
      }
    }
    if (ok) return true
  }
  return false
}

function matchCategory(
  homeRelLowered: ReadonlyArray<string>,
  systemSegmentsLowered: ReadonlyArray<string>,
  compiled: CompiledRulePack,
): Category | null {
  for (const entry of compiled.categories) {
    for (const prefix of entry.prefixes) {
      if (startsWithSegments(homeRelLowered, prefix)) return entry.category
    }
    for (const prefix of entry.systemPrefixes) {
      if (startsWithSegments(systemSegmentsLowered, prefix)) {
        return entry.category
      }
    }
  }
  return null
}

function normalizeProcessName(name: string): string {
  const lower = name.toLowerCase()
  return lower.endsWith('.exe') ? lower.slice(0, -4) : lower
}

function runningCategoryOwners(
  category: Category | null,
  runningProcessNames: ReadonlyArray<string> | undefined,
): string[] {
  if (
    category === null ||
    category.ownerProcessNames.length === 0 ||
    runningProcessNames === undefined ||
    runningProcessNames.length === 0
  ) {
    return []
  }
  const running = new Set(runningProcessNames.map(normalizeProcessName))
  const seen = new Set<string>()
  const matched: string[] = []
  for (const owner of category.ownerProcessNames) {
    const normalized = normalizeProcessName(owner)
    if (running.has(normalized) && !seen.has(normalized)) {
      seen.add(normalized)
      matched.push(owner)
    }
  }
  return matched
}

interface ZoneCheckResult {
  inSystemZone: boolean
  inHomeProtectedZone: boolean
  inCloudSync: boolean
}

const OS_TRASH_SEGMENTS_LOWER = new Set(['.trashes', '$recycle.bin'])

function hasOsTrashSegment(segmentsLower: ReadonlyArray<string>): boolean {
  return segmentsLower.some((segment) => OS_TRASH_SEGMENTS_LOWER.has(segment))
}

function checkZones(
  absoluteSegments: ReadonlyArray<string>,
  absoluteSegmentsLower: ReadonlyArray<string>,
  homeRel: ReadonlyArray<string>,
  homeRelLowered: ReadonlyArray<string>,
  isUnderHome: boolean,
  compiled: CompiledRulePack,
  platform: ClassifyContext['platform'],
  caseFold: boolean,
): ZoneCheckResult {
  const systemSegments = systemComparableSegments(absoluteSegments, platform)
  const systemZones =
    platform === 'win32'
      ? compiled.protectedWindowsSystemLower
      : caseFold
        ? compiled.protectedSystemLower
        : compiled.protectedSystemExact
  const inSystemZone =
    systemZones.some((zone) => startsWithSegments(systemSegments, zone)) ||
    hasOsTrashSegment(absoluteSegmentsLower)

  const homeZones = caseFold
    ? compiled.protectedHomeLower
    : compiled.protectedHomeExact
  const inHomeProtectedZone =
    isUnderHome && homeZones.some((zone) => startsWithSegments(homeRel, zone))

  const inCloudSync = compiled.cloudSyncLower.some(
    (cloudSegments) =>
      startsWithCloudSegments(homeRelLowered, cloudSegments) ||
      containsCloudRun(absoluteSegmentsLower, cloudSegments),
  )

  return { inSystemZone, inHomeProtectedZone, inCloudSync }
}

/** Extension without dot, lowercased; empty when none. */
function extensionOf(fileName: string): string {
  const dot = fileName.lastIndexOf('.')
  if (dot <= 0 || dot === fileName.length - 1) return ''
  return fileName.slice(dot + 1).toLowerCase()
}

export interface ClassificationInput {
  /** Absolute scanned path. */
  path: string
  logicalBytes: number
  modifiedTime: number | null
  isDir: boolean
}

export function classifyItem(
  input: ClassificationInput,
  ctx: ClassifyContext,
  pack: RulePack,
): Receipt {
  const w = pack.signalWeights
  const compiled = compileRulePack(pack)
  // Both Windows and macOS default to case-insensitive filesystems; fold case
  // for path and protected-zone matching on both platforms.
  const caseFold = ctx.platform === 'win32' || ctx.platform === 'darwin'
  const parsed = parsePathSegments(input.path, caseFold, true)
  const absoluteSegments = parsed.segments
  const absoluteSegmentsLower = caseFold
    ? absoluteSegments
    : absoluteSegments.map((segment) => segment.toLowerCase())
  const fileName = absoluteSegments.at(-1) ?? ''
  const ext = extensionOf(fileName)

  const { segments: homeRel, isUnderHome } = homeRelativeSegments(
    absoluteSegments,
    ctx.homePath,
    caseFold,
  )
  const homeRelLowered = caseFold
    ? homeRel
    : homeRel.map((segment) => segment.toLowerCase())

  const systemSegmentsLowered = systemComparableSegments(
    absoluteSegmentsLower,
    ctx.platform,
  )
  const category = matchCategory(
    homeRelLowered,
    systemSegmentsLowered,
    compiled,
  )
  const zones = checkZones(
    absoluteSegments,
    absoluteSegmentsLower,
    homeRel,
    homeRelLowered,
    isUnderHome,
    compiled,
    ctx.platform,
    caseFold,
  )

  const ageSecs =
    input.modifiedTime === null
      ? null
      : Math.max(0, ctx.nowEpochSecs - input.modifiedTime)
  const ageDays = ageSecs === null ? null : Math.floor(ageSecs / DAY_SECS)

  // ---- location classification ----
  const cacheTempByCategory = category !== null && category.rating !== 'risky'
  const inUserContent = zones.inHomeProtectedZone
  const inTempCacheZone =
    !inUserContent &&
    (compiled.tempCacheAbsoluteLower.some((zone) =>
      startsWithSegments(systemSegmentsLowered, zone),
    ) ||
      (isUnderHome &&
        compiled.tempCacheHomeLower.some((zone) =>
          startsWithSegments(homeRelLowered, zone),
        )))
  const locationClass: 'cacheTemp' | 'userContent' | 'other' = inUserContent
    ? 'userContent'
    : cacheTempByCategory || inTempCacheZone
      ? 'cacheTemp'
      : 'other'

  // ---- signal accumulation ----
  const signals: SignalContribution[] = []
  let score = 0

  // Signal 1 — category match (dominant; risky never contributes positive).
  if (category !== null && category.rating !== 'risky') {
    score += w.categoryMatch
    signals.push({
      id: 'category',
      label: `Category: ${category.label}`,
      points: w.categoryMatch,
      detail: `matched ${category.id} (${category.rating})`,
    })
  } else if (category !== null && category.rating === 'risky') {
    signals.push({
      id: 'category',
      label: `Category: ${category.label}`,
      points: 0,
      detail: 'risky category contributes zero positive points',
    })
  }

  // Signal 2 — location class.
  const locationPoints =
    locationClass === 'cacheTemp'
      ? w.locationCache
      : locationClass === 'userContent'
        ? -w.locationUserContent
        : 0
  if (locationPoints !== 0) {
    score += locationPoints
    signals.push({
      id: 'location',
      label:
        locationClass === 'cacheTemp'
          ? 'Inside a temp/cache location'
          : 'Inside user content',
      points: locationPoints,
      detail: locationClass,
    })
  }

  // Signal 3 — modification age, saturating at ~30 days (files only).
  if (!input.isDir && ageDays !== null) {
    const saturation = Math.min(ageDays / 30, 1)
    const points = Math.round(w.ageSaturating * saturation)
    if (points !== 0) {
      score += points
      signals.push({
        id: 'age',
        label: 'Untouched for a long time',
        points,
        detail: `${ageDays} days since modified`,
      })
    }
  }

  // Signals 4 & 5 — extension family and size, inside cache locations only.
  if (locationClass === 'cacheTemp') {
    if (compiled.extensions.has(ext)) {
      score += w.extensionFamily
      signals.push({
        id: 'extension',
        label: 'Regenerable file type',
        points: w.extensionFamily,
        detail: `.${ext}`,
      })
    }
    const sizeSaturation = Math.min(
      input.logicalBytes / Math.max(ctx.largeBytes, 1),
      1,
    )
    const sizePoints = Math.round(w.sizeBoostInCache * sizeSaturation)
    if (sizePoints > 0) {
      score += sizePoints
      signals.push({
        id: 'size',
        label: 'Large within cache location',
        points: sizePoints,
        detail: `${input.logicalBytes} bytes`,
      })
    }
  }

  // ---- vetoes ----
  const vetoes: string[] = []
  if (parsed.hasParentTraversal) {
    vetoes.push('path contains parent-directory traversal')
  }
  if (zones.inSystemZone) vetoes.push('protected system directory')
  if (zones.inHomeProtectedZone) vetoes.push('inside your personal folders')
  if (zones.inCloudSync)
    vetoes.push('inside a synced folder, so deletion spreads everywhere')
  const activeOwners = runningCategoryOwners(category, ctx.runningProcessNames)
  if (activeOwners.length > 0) {
    vetoes.push(`owning application is running: ${activeOwners.join(', ')}`)
  }

  const flags: Flags = {
    large: input.logicalBytes >= ctx.largeBytes,
    stale: ageSecs !== null && ageSecs >= ctx.staleSecs,
  }

  // Promotion rule: no vetoes, score at or above threshold, and when a
  // category matched, that category must be catalog-rated `safe`. Caution
  // and risky categories always land at Review first, carrying their cost
  // line. Uncategorized items rely on pure score (the heuristic path).
  const isRiskyOrCaution = category !== null && category.rating !== 'safe'
  const verdict: Verdict =
    vetoes.length === 0 && !isRiskyOrCaution && score >= pack.promotionThreshold
      ? 'safe'
      : 'review'

  const categoryReceipt =
    category === null
      ? undefined
      : { id: category.id, label: category.label, rating: category.rating }

  return {
    verdict,
    score,
    flags,
    signals,
    vetoes,
    category: categoryReceipt,
    ownerProcessNames: category?.ownerProcessNames ?? [],
  }
}

/** True when a receipt qualifies for irreversible permanent deletion. */
export function isPermanentSafeReceipt(receipt: Receipt): boolean {
  return receipt.verdict === 'safe' && receipt.category?.rating === 'safe'
}

/**
 * True when a path is protected from deletion or is a directory that contains
 * protected personal, system, or cloud-synced zones.
 */
export function isProtectedForDeletion(
  path: string,
  isDir: boolean,
  ctx: ClassifyContext,
  pack: RulePack,
): boolean {
  const compiled = compileRulePack(pack)
  const caseFold = ctx.platform === 'win32' || ctx.platform === 'darwin'
  const parsed = parsePathSegments(path, caseFold, true)
  const absoluteSegments = parsed.segments
  const absoluteSegmentsLower = caseFold
    ? absoluteSegments
    : absoluteSegments.map((segment) => segment.toLowerCase())
  const { segments: homeRel, isUnderHome } = homeRelativeSegments(
    absoluteSegments,
    ctx.homePath,
    caseFold,
  )
  const homeRelLowered = caseFold
    ? homeRel
    : homeRel.map((segment) => segment.toLowerCase())
  const zones = checkZones(
    absoluteSegments,
    absoluteSegmentsLower,
    homeRel,
    homeRelLowered,
    isUnderHome,
    compiled,
    ctx.platform,
    caseFold,
  )
  if (
    parsed.hasParentTraversal ||
    zones.inSystemZone ||
    zones.inHomeProtectedZone ||
    zones.inCloudSync
  ) {
    return true
  }
  if (!isDir) return false

  const homeSegments = segmentsOf(ctx.homePath, caseFold)
  const isHomeAncestor =
    homeSegments.length > 0 &&
    absoluteSegments.length < homeSegments.length &&
    (absoluteSegments.length === 0 ||
      startsWithSegments(homeSegments, absoluteSegments))
  const isExactHome = isUnderHome && homeRel.length === 0
  const systemSegments = systemComparableSegments(
    absoluteSegments,
    ctx.platform,
  )
  const systemZones =
    ctx.platform === 'win32'
      ? compiled.protectedWindowsSystemLower
      : caseFold
        ? compiled.protectedSystemLower
        : compiled.protectedSystemExact
  const needsSystem = systemZones.some((zone) =>
    isStrictSegmentPrefix(systemSegments, zone),
  )
  const homeZones = caseFold
    ? compiled.protectedHomeLower
    : compiled.protectedHomeExact
  const needsHomeZone =
    isUnderHome &&
    homeZones.some((zone) => isStrictSegmentPrefix(homeRel, zone))
  const hasCloudHomeAncestor =
    isUnderHome &&
    compiled.cloudSyncLower.some((prefix) =>
      isStrictSegmentPrefix(homeRelLowered, prefix),
    )

  return (
    isHomeAncestor ||
    isExactHome ||
    needsSystem ||
    needsHomeZone ||
    hasCloudHomeAncestor
  )
}

/** Deletion-cost line from the matched category, when one exists. */
export function costLineFor(receipt: Receipt, pack: RulePack): string | null {
  if (receipt.category === undefined) return null
  const category = pack.categories.find((c) => c.id === receipt.category?.id)
  return category?.costLine ?? null
}

/**
 * Walk a decoded scan tree and classify every Item the UI shows: notable
 * files and all subdirectories (the root itself is context, not a
 * suggestion).
 */
export function collectClassifiedItems(
  root: DirNode,
  ctx: ClassifyContext,
  pack: RulePack,
): ClassifiedItem[] {
  const items: ClassifiedItem[] = []

  function visit(node: DirNode): void {
    for (const child of node.children) {
      if (child.kind === 'dir') {
        const dir = child.dir
        const receipt = classifyItem(
          {
            path: dir.path,
            logicalBytes: dir.logicalBytes,
            modifiedTime: null,
            isDir: true,
          },
          ctx,
          pack,
        )
        const name = dir.path.split(/[\\/]/).filter(Boolean).pop() ?? dir.path
        items.push({
          path: dir.path,
          name,
          kind: 'dir',
          logicalBytes: dir.logicalBytes,
          modifiedTime: null,
          receipt,
        })
        visit(dir)
      } else {
        const file = child.file
        const receipt = classifyItem(
          {
            path: file.path,
            logicalBytes: file.logicalBytes,
            modifiedTime: file.modifiedTime,
            isDir: false,
          },
          ctx,
          pack,
        )
        const name = file.path.split(/[\\/]/).filter(Boolean).pop() ?? file.path
        items.push({
          path: file.path,
          name,
          kind: 'file',
          logicalBytes: file.logicalBytes,
          modifiedTime: file.modifiedTime,
          receipt,
        })
      }
    }
  }

  visit(root)
  return items.sort((a, b) => b.logicalBytes - a.logicalBytes)
}
