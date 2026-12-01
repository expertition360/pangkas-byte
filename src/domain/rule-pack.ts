/**
 * The embedded Rule Pack: versioned, schema-validated data holding
 * every scoring rule — categories, signal weights, veto conditions, and
 * protected-zone lists.
 *
 * Invalid or unknown-version data never crashes the classifier; `resolveRulePack`
 * degrades to a conservative fallback in which no item can reach
 * "Safe to clean".
 */

import { Effect, Schema } from 'effect'
import embeddedRulePackJson from './rule-pack-v1.json?raw'

export type CategoryRating = 'safe' | 'caution' | 'risky'

export interface Category {
  /** Stable identifier, e.g. "npm-cache". */
  id: string
  /** Human name shown in review lists ("npm cache"). */
  label: string
  /** Catalog rating from the cited research receipt. */
  rating: CategoryRating
  /** Concrete deletion cost shown on Review-first receipts. */
  costLine: string
  /**
   * Home-relative POSIX segment prefixes that identify this category on any
   * OS (e.g. ".npm", "Library/Caches/pip", "AppData/Local/npm-cache").
   */
  homeRelativePaths: ReadonlyArray<string>
  /**
   * Optional system-absolute POSIX segment prefixes that identify this
   * category outside the user home (e.g. "/var/lib/systemd/coredump").
   */
  systemAbsolutePaths?: ReadonlyArray<string> | undefined
  /**
   * Process names that own this data at runtime. When any are running the
   * classifier vetoes promotion and the batch layer skips the item.
   */
  ownerProcessNames: ReadonlyArray<string>
}

export interface SignalWeights {
  /** Dominant weight for a matched safe/caution category. */
  categoryMatch: number
  /** Bonus when inside an OS temp/cache location class. */
  locationCache: number
  /** Penalty when inside user-content locations (Documents et al). */
  locationUserContent: number
  /** Max points for modification age, fully saturated at ~30 days. */
  ageSaturating: number
  /** Points for regenerable extension families inside cache locations. */
  extensionFamily: number
  /** Mild size boost inside cache locations only. */
  sizeBoostInCache: number
}

export interface RulePack {
  version: number
  promotionThreshold: number
  signalWeights: SignalWeights
  categories: ReadonlyArray<Category>
  /** Optional OS temp/cache absolute roots for heuristic location scoring. */
  tempCacheAbsolute?: ReadonlyArray<string> | undefined
  /** Optional home-relative temp/cache roots for heuristic location scoring. */
  tempCacheHomeRelative?: ReadonlyArray<string> | undefined
  protectedHomeRelative: ReadonlyArray<string>
  protectedSystemAbsolute: ReadonlyArray<string>
  /** Optional Windows drive-relative system roots (e.g. "/Windows"). */
  protectedWindowsSystemAbsolute?: ReadonlyArray<string> | undefined
  cloudSyncPrefixes: ReadonlyArray<string>
  /** Regenerable extension families, lowercase without dot. */
  extensionFamilies: ReadonlyArray<string>
}

/** Named result contract for rule-pack resolution. */
export interface ResolvedRulePack {
  readonly pack: RulePack
  readonly usedFallback: boolean
}

// ---------- schema ----------

const Rating = Schema.Union([
  Schema.Literal('safe'),
  Schema.Literal('caution'),
  Schema.Literal('risky'),
])

const CategorySchema = Schema.Struct({
  id: Schema.String,
  label: Schema.String,
  rating: Rating,
  costLine: Schema.String,
  homeRelativePaths: Schema.Array(Schema.String),
  systemAbsolutePaths: Schema.optional(Schema.Array(Schema.String)),
  ownerProcessNames: Schema.Array(Schema.String),
})

const SignalWeightsSchema = Schema.Struct({
  categoryMatch: Schema.Number,
  locationCache: Schema.Number,
  locationUserContent: Schema.Number,
  ageSaturating: Schema.Number,
  extensionFamily: Schema.Number,
  sizeBoostInCache: Schema.Number,
})

const RulePackSchema = Schema.Struct({
  version: Schema.Number,
  promotionThreshold: Schema.Number,
  signalWeights: SignalWeightsSchema,
  categories: Schema.Array(CategorySchema),
  tempCacheAbsolute: Schema.optional(Schema.Array(Schema.String)),
  tempCacheHomeRelative: Schema.optional(Schema.Array(Schema.String)),
  protectedHomeRelative: Schema.Array(Schema.String),
  protectedSystemAbsolute: Schema.Array(Schema.String),
  protectedWindowsSystemAbsolute: Schema.optional(Schema.Array(Schema.String)),
  cloudSyncPrefixes: Schema.Array(Schema.String),
  extensionFamilies: Schema.Array(Schema.String),
})

/** Parse and structurally validate raw rule data. Throws on bad shapes. */
const parseRulePack = Schema.decodeUnknownSync(RulePackSchema)

function hasNonEmptySegments(rawPath: string): boolean {
  return rawPath
    .replaceAll('\\', '/')
    .split('/')
    .some(
      (segment) => segment.length > 0 && segment !== '.' && segment !== '..',
    )
}

function validateSemantics(pack: RulePack): void {
  if (!Number.isInteger(pack.version) || pack.version < 1) {
    throw new Error(
      `rule pack version must be an integer >= 1, got ${pack.version}`,
    )
  }
  if (
    !Number.isFinite(pack.promotionThreshold) ||
    pack.promotionThreshold <= 0
  ) {
    throw new Error('promotion threshold must be a positive finite number')
  }
  const weights = [
    pack.signalWeights.categoryMatch,
    pack.signalWeights.locationCache,
    pack.signalWeights.locationUserContent,
    pack.signalWeights.ageSaturating,
    pack.signalWeights.extensionFamily,
    pack.signalWeights.sizeBoostInCache,
  ]
  if (weights.some((weight) => !Number.isFinite(weight) || weight < 0)) {
    throw new Error('signal weights must be finite non-negative numbers')
  }
  const ids = new Set<string>()
  for (const category of pack.categories) {
    if (category.id.trim().length === 0) {
      throw new Error('category id must be non-empty')
    }
    if (ids.has(category.id))
      throw new Error(`duplicate category id ${category.id}`)
    ids.add(category.id)
    for (const rawPath of [
      ...category.homeRelativePaths,
      ...(category.systemAbsolutePaths ?? []),
    ]) {
      if (!hasNonEmptySegments(rawPath)) {
        throw new Error(`invalid category path in ${category.id}`)
      }
    }
  }
  for (const rawPath of [
    ...(pack.tempCacheAbsolute ?? []),
    ...(pack.tempCacheHomeRelative ?? []),
    ...pack.protectedHomeRelative,
    ...pack.protectedSystemAbsolute,
    ...(pack.protectedWindowsSystemAbsolute ?? []),
    ...pack.cloudSyncPrefixes,
  ]) {
    if (!hasNonEmptySegments(rawPath)) {
      throw new Error('protected or cloud-sync rule path must be non-empty')
    }
  }
}

// ---------- conservative fallback ----------

/**
 * Fallback pack used when embedded data fails validation. Its promotion
 * threshold is unreachable, so every item lands at Review first, while
 * baseline protected-zone and cloud-sync vetoes remain active for receipts.
 */
export const CONSERVATIVE_FALLBACK: RulePack = {
  version: 0,
  promotionThreshold: Number.MAX_SAFE_INTEGER,
  signalWeights: {
    categoryMatch: 0,
    locationCache: 0,
    locationUserContent: 0,
    ageSaturating: 0,
    extensionFamily: 0,
    sizeBoostInCache: 0,
  },
  categories: [],
  tempCacheAbsolute: [],
  tempCacheHomeRelative: [],
  protectedHomeRelative: [
    'Documents',
    'Desktop',
    'Pictures',
    'Music',
    'Movies',
    'Videos',
    'Library/Application Support',
    'Library/Accounts',
    'Library/Calendars',
    'Library/Contacts',
    'Library/Containers',
    'Library/Cookies',
    'Library/Group Containers',
    'Library/Keychains',
    'Library/Mail',
    'Library/Messages',
    'Library/Photos',
    'Library/Preferences',
    'Library/QuickLook',
    'Library/Safari',
    '.ssh',
    '.gnupg',
    '.aws',
    '.kube',
    '.azure',
    '.docker',
    '.netrc',
    '.git-credentials',
    '.config',
    '.local/share',
    '.Trash',
    'AppData/Roaming',
    'AppData/Local/Packages',
    'AppData/Local/Microsoft/Credentials',
    'AppData/Local/Microsoft/Vault',
  ],
  protectedSystemAbsolute: [
    '/System',
    '/Library',
    '/Applications',
    '/usr',
    '/bin',
    '/sbin',
    '/etc',
    '/private/etc',
    '/private/var/db',
    '/private/var/root',
    '/var/db',
    '/var/root',
    '/var/lib',
    '/lib',
    '/lib64',
    '/boot',
    '/dev',
    '/proc',
    '/sys',
    '/.Trashes',
  ],
  protectedWindowsSystemAbsolute: [
    '/Windows',
    '/Program Files',
    '/Program Files (x86)',
    '/ProgramData',
    '/$Recycle.Bin',
  ],
  cloudSyncPrefixes: [
    'Library/CloudStorage',
    'Library/Mobile Documents',
    'Dropbox',
    'Google Drive',
    'GoogleDrive',
    'OneDrive',
    'iCloud Drive',
  ],
  extensionFamilies: [],
}

/**
 * Resolve raw rule-pack data into a validated pack. On any validation
 * failure this returns the conservative fallback instead of throwing, so
 * invalid data starts the app with nothing able to reach Safe to clean.
 */
export const resolveRulePack = (rulePackJson: string): ResolvedRulePack => {
  try {
    const parsed = parseRulePack(JSON.parse(rulePackJson))
    validateSemantics(parsed)
    return { pack: parsed, usedFallback: false }
  } catch {
    return { pack: CONSERVATIVE_FALLBACK, usedFallback: true }
  }
}

/**
 * Load the rule pack inside an Effect, exposing fallback usage as part of
 * the success value so callers can surface it in diagnostics.
 */
export const loadRulePack = (
  rulePackJson: string,
): Effect.Effect<ResolvedRulePack> =>
  Effect.sync(() => resolveRulePack(rulePackJson))

/**
 * The embedded v1 pack. TypeScript and Rust consume the same JSON file so
 * destructive policy cannot drift from classification policy.
 */
export const DEFAULT_RULE_PACK_JSON: string = embeddedRulePackJson
