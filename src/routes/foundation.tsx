import { createFileRoute } from '@tanstack/react-router'
import { foundation } from '../domain/foundation'

export const Route = createFileRoute('/foundation')({
  component: FoundationPage,
})

function FoundationPage() {
  return (
    <main className="pb-doc-page" tabIndex={-1}>
      <div className="pb-doc-inner">
        <header className="pb-doc-header">
          <h1>Application stack</h1>
          <p className="pb-doc-lede">{foundation.summary}</p>
        </header>
        <ul className="pb-stack-list" aria-label="Technology stack">
          {foundation.stack.map((item) => (
            <li key={item.name} className="pb-stack-row">
              <h2>{item.name}</h2>
              <p>{item.role}</p>
            </li>
          ))}
        </ul>
      </div>
    </main>
  )
}
