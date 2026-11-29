import type { MouseEvent, ReactNode } from 'react'
import {
  HeadContent,
  Link,
  Outlet,
  Scripts,
  createRootRoute,
  useRouterState,
} from '@tanstack/react-router'
import expertitionLogoDark from '../assets/expertition360-logo-dark.png'
import expertitionLogoLight from '../assets/expertition360-logo-light.png'
import pangkasIcon from '../assets/brand/pangkas-byte-icon.webp'
import pangkasLogoOnDark from '../assets/brand/pangkas-byte-logo-on-dark.webp'
import pangkasLogoOnLight from '../assets/brand/pangkas-byte-logo-on-light.webp'
import { AppBlockingProvider } from '../app-blocking-loader'
import {
  EXPERTITION360_URL,
  isDesktopExternalOpener,
  openExternalUrl,
} from '../domain/opener-adapter'
import { ScannerPage } from '../scanner/scanner-page'
import '../styles.css'

export const Route = createRootRoute({
  head: () => ({
    meta: [
      { charSet: 'utf-8' },
      {
        name: 'viewport',
        content: 'width=device-width, initial-scale=1',
      },
      {
        name: 'color-scheme',
        content: 'light dark',
      },
      { title: 'Pangkas Byte' },
      {
        name: 'description',
        content:
          'A private desktop utility for finding and cleaning files locally.',
      },
    ],
    links: [{ rel: 'icon', type: 'image/webp', href: pangkasIcon }],
  }),
  component: RootComponent,
  notFoundComponent: NotFoundComponent,
})

function RootComponent() {
  const pathname = useRouterState({
    select: (state) => state.location.pathname,
  })
  const isScanRoute = pathname === '/'

  function handleExpertitionClick(event: MouseEvent<HTMLAnchorElement>): void {
    if (!isDesktopExternalOpener()) return
    event.preventDefault()
    void openExternalUrl(EXPERTITION360_URL)
  }

  return (
    <RootDocument>
      <AppBlockingProvider>
        <header className="site-header">
          <div className="site-header-left">
            <Link className="brand" to="/" aria-label="Pangkas Byte home">
              <picture className="brand-logo" aria-hidden="true">
                <source media="(max-width: 560px)" srcSet={pangkasIcon} />
                <source
                  media="(prefers-color-scheme: dark)"
                  srcSet={pangkasLogoOnDark}
                />
                <img src={pangkasLogoOnLight} alt="" width="600" height="200" />
              </picture>
            </Link>
            <nav className="site-nav" aria-label="Primary">
              <Link
                activeOptions={{ exact: true }}
                activeProps={{ 'aria-current': 'page' }}
                to="/"
              >
                Scan
              </Link>
              <Link activeProps={{ 'aria-current': 'page' }} to="/about">
                How to use
              </Link>
            </nav>
          </div>
          <a
            className="builder-link"
            href={EXPERTITION360_URL}
            target="_blank"
            rel="noreferrer"
            aria-label="Built by Expertition360. Open expertition360.com"
            onClick={handleExpertitionClick}
          >
            <span>Built by</span>
            <picture>
              <source
                media="(prefers-color-scheme: dark)"
                srcSet={expertitionLogoLight}
              />
              <img src={expertitionLogoDark} alt="Expertition360" />
            </picture>
          </a>
        </header>
        <div className="pb-scan-host" hidden={!isScanRoute}>
          <ScannerPage />
        </div>
        <Outlet />
      </AppBlockingProvider>
    </RootDocument>
  )
}

function RootDocument({ children }: Readonly<{ children: ReactNode }>) {
  return (
    <html lang="en">
      <head>
        <HeadContent />
      </head>
      <body>
        {children}
        <Scripts />
      </body>
    </html>
  )
}

function NotFoundComponent() {
  return (
    <main className="pb-doc-page" tabIndex={-1}>
      <div className="pb-doc-inner">
        <h1>Page not found</h1>
        <p className="pb-doc-lede">
          The requested page is not part of Pangkas Byte.
        </p>
        <Link className="pb-btn pb-btn--primary" to="/">
          Return to scan
        </Link>
      </div>
    </main>
  )
}
