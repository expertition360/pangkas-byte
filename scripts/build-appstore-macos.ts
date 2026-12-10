import { spawnSync } from 'node:child_process'
import { access, readFile, writeFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Schema } from 'effect'

const DEFAULT_TARGET = 'universal-apple-darwin'
const DEFAULT_PROVISIONING_PROFILE = 'src-tauri/embedded.provisionprofile'
const ENTITLEMENTS_TEMPLATE_PATH =
  'src-tauri/Entitlements.appstore.template.plist'
const LOCAL_ENTITLEMENTS_PATH = 'src-tauri/Entitlements.local.plist'
const LOCAL_TAURI_CONFIG_PATH = 'src-tauri/tauri.appstore.local.conf.json'
const TAURI_CONFIG_PATH = 'src-tauri/tauri.conf.json'

const TauriConfigSummary = Schema.Struct({
  productName: Schema.String,
  version: Schema.String,
  identifier: Schema.String,
})

const decodeTauriConfigSummary = Schema.decodeUnknownSync(TauriConfigSummary)

export interface AppStoreBuildPlan {
  readonly appName: string
  readonly appVersion: string
  readonly identifier: string
  readonly teamId: string
  readonly signingIdentity: string
  readonly installerIdentity: string
  readonly provisioningProfilePath: string
  readonly target: string
  readonly bundleVersion?: string
}

export interface AppStoreTauriOverride {
  readonly bundle: {
    readonly category: 'Utility'
    readonly macOS: {
      readonly entitlements: string
      readonly files: {
        readonly 'embedded.provisionprofile': string
      }
      readonly bundleVersion?: string
    }
  }
}

export function validateTeamId(raw: string): string {
  const trimmed = raw.trim().toUpperCase()
  if (!/^[A-Z0-9]{10}$/.test(trimmed)) {
    throw new Error(
      'APPLE_TEAM_ID must be a 10-character alphanumeric Apple Developer Team ID.',
    )
  }
  return trimmed
}

export function validateBundleVersion(raw: string): string {
  const trimmed = raw.trim()
  if (!/^\d+(?:\.\d+){0,2}$/.test(trimmed)) {
    throw new Error(
      'APPLE_BUNDLE_VERSION must contain 1 to 3 dot-separated integer components (for example "1" or "0.1.1").',
    )
  }
  return trimmed
}

export function renderEntitlementsTemplate(
  template: string,
  teamId: string,
  identifier: string,
): string {
  const validatedTeamId = validateTeamId(teamId)
  const trimmedId = identifier.trim()
  if (trimmedId.length === 0) {
    throw new Error('Application identifier must be non-empty.')
  }
  const rendered = template
    .replaceAll('${APPLE_TEAM_ID}', validatedTeamId)
    .replaceAll('${APP_IDENTIFIER}', trimmedId)
  if (/\$\{[^}]+\}/.test(rendered)) {
    throw new Error(
      'Entitlements template still contains an unexpanded placeholder.',
    )
  }
  return rendered
}

export function createAppStoreTauriOverride(
  provisioningProfilePath: string,
  entitlementsPath: string,
  bundleVersion?: string,
): AppStoreTauriOverride {
  if (bundleVersion !== undefined) {
    return {
      bundle: {
        category: 'Utility',
        macOS: {
          entitlements: entitlementsPath,
          files: {
            'embedded.provisionprofile': provisioningProfilePath,
          },
          bundleVersion: validateBundleVersion(bundleVersion),
        },
      },
    }
  }
  return {
    bundle: {
      category: 'Utility',
      macOS: {
        entitlements: entitlementsPath,
        files: {
          'embedded.provisionprofile': provisioningProfilePath,
        },
      },
    },
  }
}

export function resolveAppStoreBuildPlan(
  env: Readonly<NodeJS.ProcessEnv>,
  configSummary: {
    readonly productName: string
    readonly version: string
    readonly identifier: string
  },
): AppStoreBuildPlan {
  const teamIdRaw = env.APPLE_TEAM_ID?.trim() ?? ''
  if (teamIdRaw.length === 0) {
    throw new Error(
      'Missing APPLE_TEAM_ID. Set your 10-character Apple Developer Team ID in the environment.',
    )
  }
  const teamId = validateTeamId(teamIdRaw)

  const signingIdentity = env.APPLE_SIGNING_IDENTITY?.trim() ?? ''
  if (signingIdentity.length === 0) {
    throw new Error(
      'Missing APPLE_SIGNING_IDENTITY (for example "Apple Distribution: Your Name (TEAMID)"). Check with: security find-identity -v -p codesigning',
    )
  }

  const installerIdentity = env.APPLE_INSTALLER_IDENTITY?.trim() ?? ''
  if (installerIdentity.length === 0) {
    throw new Error(
      'Missing APPLE_INSTALLER_IDENTITY (for example "3rd Party Mac Developer Installer: Your Name (TEAMID)"). Check with: security find-identity -v -p macappstore',
    )
  }

  const provisioningProfilePath = resolve(
    env.APPLE_PROVISIONING_PROFILE?.trim() || DEFAULT_PROVISIONING_PROFILE,
  )
  const target = env.APPLE_TARGET?.trim() || DEFAULT_TARGET
  const rawBundleVersion = env.APPLE_BUNDLE_VERSION?.trim()
  const bundleVersion =
    rawBundleVersion !== undefined && rawBundleVersion.length > 0
      ? validateBundleVersion(rawBundleVersion)
      : undefined

  return {
    appName: configSummary.productName,
    appVersion: configSummary.version,
    identifier: configSummary.identifier,
    teamId,
    signingIdentity,
    installerIdentity,
    provisioningProfilePath,
    target,
    bundleVersion,
  }
}

function runOrFail(
  command: string,
  args: readonly string[],
  env: NodeJS.ProcessEnv,
): void {
  const result = spawnSync(command, args, { env, stdio: 'inherit' })
  if (result.error !== undefined) {
    throw result.error
  }
  if (result.status !== 0) {
    process.exit(result.status ?? 1)
  }
}

async function main(): Promise<void> {
  if (process.platform !== 'darwin') {
    throw new Error('Mac App Store packaging must run on macOS.')
  }

  const dryRun = process.argv.includes('--dry-run')
  const configSummary = decodeTauriConfigSummary(
    JSON.parse(await readFile(TAURI_CONFIG_PATH, 'utf8')),
  )
  const plan = resolveAppStoreBuildPlan(process.env, configSummary)

  try {
    await access(plan.provisioningProfilePath)
  } catch {
    throw new Error(
      `Provisioning profile not found at ${plan.provisioningProfilePath}. Download a Mac App Store Connect profile for ${plan.identifier} or set APPLE_PROVISIONING_PROFILE.`,
    )
  }

  const template = await readFile(ENTITLEMENTS_TEMPLATE_PATH, 'utf8')
  const entitlements = renderEntitlementsTemplate(
    template,
    plan.teamId,
    plan.identifier,
  )
  const override = createAppStoreTauriOverride(
    plan.provisioningProfilePath,
    './Entitlements.local.plist',
    plan.bundleVersion,
  )

  await writeFile(LOCAL_ENTITLEMENTS_PATH, entitlements, 'utf8')
  await writeFile(
    LOCAL_TAURI_CONFIG_PATH,
    `${JSON.stringify(override, null, 2)}\n`,
    'utf8',
  )

  const appBundlePath = `src-tauri/target/${plan.target}/release/bundle/macos/${plan.appName}.app`
  const pkgFileName = `${plan.appName.replaceAll(' ', '-')}_${plan.appVersion}_appstore.pkg`

  if (dryRun) {
    console.info(
      `Prepared gitignored App Store config (${LOCAL_ENTITLEMENTS_PATH}, ${LOCAL_TAURI_CONFIG_PATH}).`,
    )
    console.info(`Dry run complete. Next build target: ${appBundlePath}`)
    return
  }

  const buildEnv: NodeJS.ProcessEnv = {
    ...process.env,
    APPLE_SIGNING_IDENTITY: plan.signingIdentity,
  }

  runOrFail(
    process.execPath,
    [
      'run',
      'desktop:build',
      '--',
      '--bundles',
      'app',
      '--target',
      plan.target,
      '--features',
      'app-store',
      '--config',
      LOCAL_TAURI_CONFIG_PATH,
    ],
    buildEnv,
  )

  runOrFail(
    'xcrun',
    [
      'productbuild',
      '--sign',
      plan.installerIdentity,
      '--component',
      appBundlePath,
      '/Applications',
      pkgFileName,
    ],
    process.env,
  )

  console.info(`Created signed Mac App Store package: ${pkgFileName}`)
  console.info(
    `Validate or upload with Transporter, or run:\n  xcrun altool --upload-app --type macos --file "${pkgFileName}" --apiKey "$APPLE_API_KEY_ID" --apiIssuer "$APPLE_API_ISSUER"`,
  )
}

if (
  process.argv[1] !== undefined &&
  resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  await main()
}
