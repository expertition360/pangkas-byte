import type {
  CleanupReviewCategorySummary,
  ResultFilter,
  ResultReadySnapshot,
} from '../domain/result-model'
import type { UserSettings } from '../domain/gateway'

export type Phase =
  'pick' | 'scanning' | 'results' | 'review' | 'report' | 'error'
export type Filter = ResultFilter
export type Preset = 'quick' | 'standard' | 'deep'
export type RefreshState = 'idle' | 'pending' | 'ready' | 'partial' | 'error'
export type RefreshMode = 'incremental' | 'full'

export type ResultMetadata = Pick<
  ResultReadySnapshot,
  'scanId' | 'unknownGapTotal' | 'policySkips' | 'cancelled' | 'incomplete'
>

export interface ReviewSummary {
  total: number
  included: number
  estimatedBytes: number
  hasReviewItems: boolean
  permanentAllowed: boolean
  categories?: ReadonlyArray<CleanupReviewCategorySummary>
}

export const FILTERS: ReadonlyArray<[Filter, string]> = [
  ['all', 'All'],
  ['safe', 'Safe to clean'],
  ['review', 'Review first'],
  ['large', 'Large'],
  ['stale', 'Stale'],
]

export const PRESETS: ReadonlyArray<{
  id: Preset
  label: string
  description: string
  settings: UserSettings
}> = [
  {
    id: 'quick',
    label: 'Quick look',
    description:
      'Only items that rebuild automatically. Smallest space reclaimed.',
    settings: { staleDays: 180, largeMb: 500 },
  },
  {
    id: 'standard',
    label: 'Standard',
    description:
      'Adds files untouched for months and large items you may have forgotten.',
    settings: { staleDays: 90, largeMb: 100 },
  },
  {
    id: 'deep',
    label: 'Deep clean',
    description:
      'Everything in Standard, plus older build folders and archives.',
    settings: { staleDays: 30, largeMb: 25 },
  },
]

export function presetFor(settings: UserSettings): Preset | null {
  const match = PRESETS.find(
    (preset) =>
      preset.settings.staleDays === settings.staleDays &&
      preset.settings.largeMb === settings.largeMb,
  )
  return match?.id ?? null
}

export function VerdictBadge({ verdict }: { verdict: 'safe' | 'review' }) {
  return verdict === 'safe' ? (
    <span className="pb-badge pb-badge--safe">Safe to clean</span>
  ) : (
    <span className="pb-badge pb-badge--review">Review first</span>
  )
}

export function LoadingSpinner({
  size = 'sm',
  label,
}: Readonly<{
  size?: 'sm' | 'md'
  label?: string
}>) {
  return (
    <progress
      className={`pb-spinner pb-spinner--${size}`}
      aria-label={label}
      aria-hidden={label === undefined ? true : undefined}
    />
  )
}
