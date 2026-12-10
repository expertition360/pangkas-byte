import { useEffect, useState } from 'react'
import { Folder, HardDrives, House } from '@phosphor-icons/react'
import type { UserSettings } from '../domain/gateway'
import { PRESETS, presetFor } from './scanner-shared'

const MIN_STALE_DAYS = 1
const MAX_STALE_DAYS = 3650
const MIN_LARGE_MB = 1
const MAX_LARGE_MB = 1_048_576

function parseBoundedInteger(
  raw: string,
  min: number,
  max: number,
): number | null {
  const trimmed = raw.trim()
  if (!/^\d+$/.test(trimmed)) return null
  const value = Number(trimmed)
  if (!Number.isSafeInteger(value) || value < min || value > max) return null
  return value
}

export function PickScreen(props: {
  isDesktop: boolean
  sandboxed?: boolean
  homeNeedsGrant?: boolean
  selected: 'home' | 'volume' | 'folder'
  onSelect: (value: 'home' | 'volume' | 'folder') => void
  target: string
  displayTarget: string
  homePath: string
  pickerPending: 'volume' | 'folder' | null
  onPickTarget: (kind: 'volume' | 'folder') => void
  onStart: () => void
  settings: UserSettings
  settingsStatus: 'idle' | 'saving' | 'saved'
  settingsError: string | null
  onApplyPreset: (preset: UserSettings) => void
  onAdvancedChange: (patch: Partial<UserSettings>) => void
}) {
  const activePreset = presetFor(props.settings)
  const [staleDraft, setStaleDraft] = useState(() =>
    String(props.settings.staleDays),
  )
  const [largeDraft, setLargeDraft] = useState(() =>
    String(props.settings.largeMb),
  )

  useEffect(() => {
    setStaleDraft(String(props.settings.staleDays))
  }, [props.settings.staleDays])

  useEffect(() => {
    setLargeDraft(String(props.settings.largeMb))
  }, [props.settings.largeMb])

  const staleValid =
    parseBoundedInteger(staleDraft, MIN_STALE_DAYS, MAX_STALE_DAYS) !== null
  const largeValid =
    parseBoundedInteger(largeDraft, MIN_LARGE_MB, MAX_LARGE_MB) !== null

  function handleStaleChange(raw: string): void {
    setStaleDraft(raw)
    const parsed = parseBoundedInteger(raw, MIN_STALE_DAYS, MAX_STALE_DAYS)
    if (parsed !== null && parsed !== props.settings.staleDays) {
      props.onAdvancedChange({ staleDays: parsed })
    }
  }

  function handleLargeChange(raw: string): void {
    setLargeDraft(raw)
    const parsed = parseBoundedInteger(raw, MIN_LARGE_MB, MAX_LARGE_MB)
    if (parsed !== null && parsed !== props.settings.largeMb) {
      props.onAdvancedChange({ largeMb: parsed })
    }
  }

  function normalizeStaleDraft(): void {
    const parsed = parseBoundedInteger(
      staleDraft,
      MIN_STALE_DAYS,
      MAX_STALE_DAYS,
    )
    if (parsed === null) {
      setStaleDraft(String(props.settings.staleDays))
      return
    }
    setStaleDraft(String(parsed))
    if (parsed !== props.settings.staleDays) {
      props.onAdvancedChange({ staleDays: parsed })
    }
  }

  function normalizeLargeDraft(): void {
    const parsed = parseBoundedInteger(largeDraft, MIN_LARGE_MB, MAX_LARGE_MB)
    if (parsed === null) {
      setLargeDraft(String(props.settings.largeMb))
      return
    }
    setLargeDraft(String(parsed))
    if (parsed !== props.settings.largeMb) {
      props.onAdvancedChange({ largeMb: parsed })
    }
  }

  return (
    <section
      className="pb-workspace pb-workspace--centered"
      aria-label="Pick a scan target and preset"
    >
      <div className="pb-screen-scroll">
        <div className="pb-sheet">
          <div className="pb-sheet-header">
            <div>
              <h2 className="pb-sheet-title">What should I look at?</h2>
              <p className="pb-sheet-subtitle">
                Choose a location to scan locally. No files change until you
                confirm a cleanup.
              </p>
            </div>
          </div>

          <fieldset className="pb-fieldset">
            <legend className="pb-section-label">Location</legend>
            <div className="pb-targets">
              <button
                type="button"
                className={`pb-target ${props.selected === 'home' ? 'pb-target--selected' : ''}`}
                aria-pressed={props.selected === 'home'}
                onClick={() => props.onSelect('home')}
              >
                <span className="pb-target-heading">
                  <House className="pb-target-icon" aria-hidden="true" />
                  <span className="pb-target-name">Home folder</span>
                </span>
                <span className="pb-target-meta">
                  {props.sandboxed && props.homeNeedsGrant
                    ? `${props.homePath} · grant folder access on scan`
                    : props.homePath}
                </span>
              </button>
              {props.isDesktop && (
                <>
                  <button
                    type="button"
                    className={`pb-target ${props.selected === 'folder' ? 'pb-target--selected' : ''}`}
                    aria-pressed={props.selected === 'folder'}
                    disabled={props.pickerPending !== null}
                    onClick={() => props.onPickTarget('folder')}
                  >
                    <span className="pb-target-heading">
                      <Folder className="pb-target-icon" aria-hidden="true" />
                      <span className="pb-target-name">
                        {props.pickerPending === 'folder'
                          ? 'Opening folders…'
                          : 'Choose folder…'}
                      </span>
                    </span>
                    <span className="pb-target-meta">
                      {props.selected === 'folder'
                        ? props.target
                        : 'Pick any folder. Every file stays selectable.'}
                    </span>
                  </button>
                  <button
                    type="button"
                    className={`pb-target ${props.selected === 'volume' ? 'pb-target--selected' : ''}`}
                    aria-pressed={props.selected === 'volume'}
                    disabled={props.pickerPending !== null}
                    onClick={() => props.onPickTarget('volume')}
                  >
                    <span className="pb-target-heading">
                      <HardDrives
                        className="pb-target-icon"
                        aria-hidden="true"
                      />
                      <span className="pb-target-name">
                        {props.pickerPending === 'volume'
                          ? 'Opening disks…'
                          : 'Choose disk…'}
                      </span>
                    </span>
                    <span className="pb-target-meta">
                      {props.selected === 'volume'
                        ? `${props.target} · full disk scans take longer`
                        : props.sandboxed
                          ? 'Pick a mounted disk or folder to grant read/write access.'
                          : 'Pick a mounted disk. Full Disk Access may be required.'}
                    </span>
                  </button>
                </>
              )}
            </div>
          </fieldset>

          <fieldset className="pb-fieldset">
            <legend className="pb-section-label">Cleaning depth</legend>
            <div className="pb-targets pb-targets--presets">
              {PRESETS.map((preset) => (
                <button
                  key={preset.id}
                  type="button"
                  className={`pb-target ${activePreset === preset.id ? 'pb-target--selected' : ''}`}
                  data-testid={`preset-${preset.id}`}
                  aria-pressed={activePreset === preset.id}
                  onClick={() => props.onApplyPreset(preset.settings)}
                >
                  <span className="pb-target-name">{preset.label}</span>
                  <span className="pb-target-meta">{preset.description}</span>
                </button>
              ))}
            </div>
          </fieldset>

          <details className="pb-advanced">
            <summary className="pb-advanced-summary">
              Advanced thresholds
            </summary>
            <div className="pb-advanced-body">
              <div className="pb-advanced-fields">
                <div className="pb-field">
                  <label htmlFor="pb-stale-days">Stale after (days)</label>
                  <input
                    id="pb-stale-days"
                    type="number"
                    min={MIN_STALE_DAYS}
                    max={MAX_STALE_DAYS}
                    step={1}
                    inputMode="numeric"
                    value={staleDraft}
                    aria-invalid={!staleValid || undefined}
                    aria-describedby={
                      staleValid ? undefined : 'pb-stale-days-error'
                    }
                    onChange={(event) => handleStaleChange(event.target.value)}
                    onBlur={normalizeStaleDraft}
                    onKeyDown={(event) => {
                      if (event.key === 'Enter') normalizeStaleDraft()
                    }}
                    className="pb-input"
                  />
                  {!staleValid && (
                    <span id="pb-stale-days-error" className="pb-field-error">
                      Enter a whole number from {MIN_STALE_DAYS} to{' '}
                      {MAX_STALE_DAYS.toLocaleString()}.
                    </span>
                  )}
                </div>
                <div className="pb-field">
                  <label htmlFor="pb-large-mb">Large line (MB)</label>
                  <input
                    id="pb-large-mb"
                    type="number"
                    min={MIN_LARGE_MB}
                    max={MAX_LARGE_MB}
                    step={1}
                    inputMode="numeric"
                    value={largeDraft}
                    aria-invalid={!largeValid || undefined}
                    aria-describedby={
                      largeValid ? undefined : 'pb-large-mb-error'
                    }
                    onChange={(event) => handleLargeChange(event.target.value)}
                    onBlur={normalizeLargeDraft}
                    onKeyDown={(event) => {
                      if (event.key === 'Enter') normalizeLargeDraft()
                    }}
                    className="pb-input"
                  />
                  {!largeValid && (
                    <span id="pb-large-mb-error" className="pb-field-error">
                      Enter a whole number from {MIN_LARGE_MB} to{' '}
                      {MAX_LARGE_MB.toLocaleString()}.
                    </span>
                  )}
                </div>
              </div>
              <div className="pb-advanced-meta">
                <p className="pb-reason">
                  Threshold changes apply to your next scan.
                </p>
                {props.settingsStatus !== 'idle' && (
                  <p className="pb-settings-status" role="status">
                    {props.settingsStatus === 'saving'
                      ? 'Saving settings…'
                      : props.isDesktop
                        ? 'Settings saved.'
                        : 'Web preview settings apply to this session.'}
                  </p>
                )}
              </div>
              {props.settingsError !== null && (
                <p className="pb-inline-error" role="alert">
                  {props.settingsError}
                </p>
              )}
            </div>
          </details>

          <div className="pb-selected-target" aria-live="polite">
            <span>Selected location</span>
            <code>{props.displayTarget}</code>
          </div>
          {!props.isDesktop && (
            <p className="pb-preview-note">
              Web preview scans the built-in demo volume so you can inspect
              every step without the desktop app.
            </p>
          )}
        </div>
      </div>

      <footer className="pb-cta-footer" data-testid="pick-cta-footer">
        <span className="pb-cta-copy">
          Ready to scan <code>{props.displayTarget}</code>
        </span>
        <button
          type="button"
          className="pb-btn pb-btn--primary"
          disabled={props.pickerPending !== null}
          onClick={props.onStart}
        >
          Scan
        </button>
      </footer>
    </section>
  )
}

export function ScanErrorScreen(props: {
  message: string
  onRetry?: () => void
  onBack: () => void
}) {
  return (
    <section
      className="pb-workspace pb-workspace--centered"
      aria-label="Scan error"
    >
      <div className="pb-screen-scroll">
        <div className="pb-sheet pb-sheet--narrow pb-scanning-sheet">
          <h2 className="pb-sheet-title">Scan could not finish</h2>
          <p className="pb-permanent-warn" role="alert">
            {props.message}
          </p>
          <p className="pb-reason">
            The desktop shell returned an error. Your files were not changed.
          </p>
        </div>
      </div>
      <footer className="pb-cta-footer" data-testid="error-cta-footer">
        <span className="pb-cta-copy">No files were modified.</span>
        <div className="pb-footer-actions">
          {props.onRetry !== undefined && (
            <button
              type="button"
              className="pb-btn pb-btn--primary"
              onClick={props.onRetry}
            >
              Scan again
            </button>
          )}
          <button type="button" className="pb-btn" onClick={props.onBack}>
            Back to start
          </button>
        </div>
      </footer>
    </section>
  )
}
