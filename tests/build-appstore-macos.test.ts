import { readFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import {
  createAppStoreTauriOverride,
  renderEntitlementsTemplate,
  resolveAppStoreBuildPlan,
  validateBundleVersion,
  validateTeamId,
} from '../scripts/build-appstore-macos'

describe('Mac App Store packaging script helpers', () => {
  it('validates Apple Team IDs and bundle versions strictly', () => {
    expect(validateTeamId(' ab12cd34ef ')).toBe('AB12CD34EF')
    expect(() => validateTeamId('SHORT')).toThrow('10-character')
    expect(() => validateTeamId('TEAM-12345')).toThrow('10-character')

    expect(validateBundleVersion('1')).toBe('1')
    expect(validateBundleVersion('0.1.2')).toBe('0.1.2')
    expect(() => validateBundleVersion('v0.1.2')).toThrow('dot-separated')
    expect(() => validateBundleVersion('1.2.3.4')).toThrow('dot-separated')
  })

  it('renders the tracked App Store entitlements template without remaining placeholders', async () => {
    const templatePath = resolve(
      'src-tauri/Entitlements.appstore.template.plist',
    )
    const template = await readFile(templatePath, 'utf8')
    const rendered = renderEntitlementsTemplate(
      template,
      'ABC123DEF4',
      'com.expertition360.pangkasbyte',
    )

    expect(rendered).toContain('<key>com.apple.security.app-sandbox</key>')
    expect(rendered).toContain('<key>com.apple.security.network.client</key>')
    expect(rendered).toContain(
      '<key>com.apple.security.files.user-selected.read-write</key>',
    )
    expect(rendered).toContain(
      '<key>com.apple.security.files.bookmarks.app-scope</key>',
    )
    expect(rendered).toContain(
      '<string>ABC123DEF4.com.expertition360.pangkasbyte</string>',
    )
    expect(rendered).toContain('<string>ABC123DEF4</string>')
    expect(rendered).not.toMatch(/\$\{[^}]+\}/)
  })

  it('builds a valid Tauri App Store override with optional bundleVersion', () => {
    const base = createAppStoreTauriOverride(
      '/tmp/embedded.provisionprofile',
      './Entitlements.local.plist',
    )
    expect(base).toEqual({
      bundle: {
        category: 'Utility',
        macOS: {
          entitlements: './Entitlements.local.plist',
          files: {
            'embedded.provisionprofile': '/tmp/embedded.provisionprofile',
          },
        },
      },
    })

    const withVersion = createAppStoreTauriOverride(
      '/tmp/embedded.provisionprofile',
      './Entitlements.local.plist',
      '42',
    )
    expect(withVersion.bundle.macOS.bundleVersion).toBe('42')
  })

  it('requires explicit Apple signing inputs and resolves a complete local plan', () => {
    const configSummary = {
      productName: 'Pangkas Byte',
      version: '0.1.0',
      identifier: 'com.expertition360.pangkasbyte',
    }

    expect(() => resolveAppStoreBuildPlan({}, configSummary)).toThrow(
      'APPLE_TEAM_ID',
    )
    expect(() =>
      resolveAppStoreBuildPlan({ APPLE_TEAM_ID: 'ABC123DEF4' }, configSummary),
    ).toThrow('APPLE_SIGNING_IDENTITY')
    expect(() =>
      resolveAppStoreBuildPlan(
        {
          APPLE_TEAM_ID: 'ABC123DEF4',
          APPLE_SIGNING_IDENTITY: 'Apple Distribution: Example (ABC123DEF4)',
        },
        configSummary,
      ),
    ).toThrow('APPLE_INSTALLER_IDENTITY')

    const plan = resolveAppStoreBuildPlan(
      {
        APPLE_TEAM_ID: 'abc123def4',
        APPLE_SIGNING_IDENTITY: 'Apple Distribution: Example (ABC123DEF4)',
        APPLE_INSTALLER_IDENTITY:
          '3rd Party Mac Developer Installer: Example (ABC123DEF4)',
        APPLE_PROVISIONING_PROFILE: '/tmp/test.provisionprofile',
        APPLE_BUNDLE_VERSION: '7',
      },
      configSummary,
    )

    expect(plan).toEqual({
      appName: 'Pangkas Byte',
      appVersion: '0.1.0',
      identifier: 'com.expertition360.pangkasbyte',
      teamId: 'ABC123DEF4',
      signingIdentity: 'Apple Distribution: Example (ABC123DEF4)',
      installerIdentity:
        '3rd Party Mac Developer Installer: Example (ABC123DEF4)',
      provisioningProfilePath: resolve('/tmp/test.provisionprofile'),
      target: 'universal-apple-darwin',
      bundleVersion: '7',
    })
  })
})
