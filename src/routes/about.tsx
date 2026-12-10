import { createFileRoute } from '@tanstack/react-router'

export const Route = createFileRoute('/about')({
  component: GuidePage,
})

const GUIDE_STEPS: ReadonlyArray<{ title: string; body: string }> = [
  {
    title: 'Choose a location',
    body: 'Scan your home folder, one folder, or a full disk. A selected folder keeps every file visible for review.',
  },
  {
    title: 'Review the results',
    body: 'Use the Explorer tree and treemap together to inspect size, full path, and why each item received its verdict.',
  },
  {
    title: 'Move items to Trash',
    body: 'Select items, open the cleanup review, and send them to Trash first. Review-first items cannot be deleted permanently.',
  },
  {
    title: 'Restore when needed',
    body: 'After a Trash cleanup, use Restore last cleanup before you empty your operating system Trash (or Recycle Bin on Windows).',
  },
]

function GuidePage() {
  return (
    <main className="pb-doc-page" tabIndex={-1}>
      <div className="pb-doc-inner">
        <header className="pb-doc-header">
          <h1>Scan, review, clean, and restore.</h1>
          <p className="pb-doc-lede">
            Pangkas Byte scans directly on your machine. It does not change any
            file until you review a cleanup batch and confirm it.
          </p>
        </header>

        <ol className="pb-guide-steps" aria-label="Four cleanup steps">
          {GUIDE_STEPS.map((step) => (
            <li key={step.title} className="pb-guide-step">
              <h2>{step.title}</h2>
              <p>{step.body}</p>
            </li>
          ))}
        </ol>

        <section className="pb-guide-access" aria-labelledby="access-heading">
          <h2 id="access-heading">If a scan shows unreadable folders</h2>
          <p>
            On macOS, Mac App Store builds use folder permissions: choose the
            folder or disk you want to scan to grant access. Direct macOS builds
            outside the App Store can also grant Full Disk Access in System
            Settings, then Privacy &amp; Security and Full Disk Access, and
            reopen the app.
          </p>
          <p>
            On Linux and Windows, folders owned by another account or protected
            by system permissions stay unreadable unless your account has read
            access.
          </p>
          <p>
            Pangkas Byte reports access gaps directly instead of treating
            unreadable folders as empty.
          </p>
        </section>
      </div>
    </main>
  )
}
