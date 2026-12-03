;(() => {
  'use strict'

  // 1. Hero workbench preview tabs + light/dark toggle for Explorer + Rings
  const VIEWS = {
    rings: {
      light: '/assets/screenshots/explorer-rings-light.png',
      dark: '/assets/screenshots/explorer-rings-dark.png',
      alt: 'Pangkas Byte Explorer treegrid paired with the concentric Rings Chart',
      caption:
        'Parent-first, largest-first Explorer paired with a synced concentric Rings Chart across 36.6 GB in /Users/demo.',
      supportsDark: true,
    },
    safe: {
      light: '/assets/screenshots/safe-to-clean.png',
      alt: 'Safe to clean filter selecting all eligible caches across pages with chart highlights',
      caption:
        'Filter to Safe to clean in a largest-first list and select all 5 matches across pages (9.8 GB estimated cleanup) with synced chart outlines.',
      supportsDark: false,
    },
    treemap: {
      light: '/assets/screenshots/treemap-view.png',
      alt: 'Pangkas Byte Treemap Chart synchronized with Explorer selection',
      caption:
        'Switch between concentric Rings and proportional Treemap views from the chart footer while keeping selection in sync.',
      supportsDark: false,
    },
    review: {
      light: '/assets/screenshots/cleanup-review.png',
      alt: 'Category-grouped cleanup review screen before moving items to Trash',
      caption:
        'Every cleanup root is grouped by category and verdict before moving items to OS Trash with a local undo manifest.',
      supportsDark: false,
    },
  }

  let currentView = 'rings'
  let darkRings = false
  const imgEl = document.getElementById('heroPreviewImg')
  const capEl = document.getElementById('heroPreviewCaption')
  const themeBtn = document.getElementById('heroThemeBtn')
  const viewTabs = Array.from(
    document.querySelectorAll('.showcase-tabs [role="tab"]'),
  )

  function renderPreview() {
    const spec = VIEWS[currentView]
    if (!spec || !imgEl || !capEl) return
    imgEl.src = spec.supportsDark && darkRings ? spec.dark : spec.light
    imgEl.alt = spec.alt
    capEl.textContent = spec.caption
    if (themeBtn) {
      themeBtn.hidden = !spec.supportsDark
      themeBtn.setAttribute('aria-pressed', String(darkRings))
      themeBtn.textContent = darkRings ? 'Light mode' : 'Dark mode'
    }
    viewTabs.forEach((btn) => {
      btn.setAttribute(
        'aria-selected',
        String(btn.dataset.view === currentView),
      )
    })
  }

  viewTabs.forEach((btn) => {
    btn.addEventListener('click', () => {
      currentView = btn.dataset.view || 'rings'
      renderPreview()
    })
  })

  if (themeBtn) {
    themeBtn.addEventListener('click', () => {
      darkRings = !darkRings
      renderPreview()
    })
  }

  // 2. Interactive Scoring Receipt Explorer
  const RECEIPTS = {
    derived: {
      title: 'DerivedData',
      verdict: 'Safe to clean',
      safe: true,
      flags: ['Large', 'Stale'],
      size: '8.6 GB',
      path: '/Users/demo/Library/Developer/Xcode/DerivedData',
      summary:
        'Xcode DerivedData rebuilds indexes, intermediates, and build products automatically on the next build.',
      signals: [
        ['Category match: Xcode DerivedData (safe)', '+45', 'sig-pos'],
        ['Modification age: untouched 48 days', '+20', 'sig-pos'],
        [
          'Hard vetoes: running owner, protected zone, cloud sync',
          '0 vetoes',
          'sig-neutral',
        ],
      ],
      mode: 'Eligible for bulk Trash batch',
    },
    npm: {
      title: '.npm',
      verdict: 'Safe to clean',
      safe: true,
      flags: ['Large'],
      size: '1.2 GB',
      path: '/Users/demo/.npm',
      summary:
        'npm content-addressable package cache re-downloads packages on demand if cleared.',
      signals: [
        ['Category match: npm package cache (safe)', '+45', 'sig-pos'],
        ['Location class: user dot-cache directory', '+15', 'sig-pos'],
        [
          'Hard vetoes: running owner, protected zone, cloud sync',
          '0 vetoes',
          'sig-neutral',
        ],
      ],
      mode: 'Eligible for bulk Trash batch',
    },
    movies: {
      title: 'Movies',
      verdict: 'Review first',
      safe: false,
      flags: ['Large'],
      size: '21.5 GB',
      path: '/Users/demo/Movies',
      summary:
        'User content roots are structurally protected. Pangkas Byte never recommends bulk deletion on personal media folders.',
      signals: [
        ['Category match: none (user content root)', '0', 'sig-neutral'],
        ['Protected zone veto: current-user media folder', 'VETO', 'sig-veto'],
        [
          'Final verdict: score proposes, vetoes dispose',
          'Review first',
          'sig-veto',
        ],
      ],
      mode: 'Trash only, single-item confirmation required',
    },
    docker: {
      title: 'Docker cache (running)',
      verdict: 'Review first',
      safe: false,
      flags: ['Large'],
      size: '6.4 GB',
      path: '/Users/demo/Library/Containers/com.docker.docker',
      summary:
        'A live owner process (Docker Desktop) was detected during scan setup. Deleting active container state risks corrupting running images.',
      signals: [
        ['Category match: container runtime cache', '+30', 'sig-pos'],
        ['Owner-process veto: Docker Desktop is running', 'VETO', 'sig-veto'],
        [
          'Cleanup guard: skipped automatically if process starts later',
          'Protected',
          'sig-veto',
        ],
      ],
      mode: 'Quit owning app before inspecting or moving to Trash',
    },
  }

  const receiptBtns = Array.from(document.querySelectorAll('.receipt-item'))
  function renderReceipt(key) {
    const r = RECEIPTS[key]
    if (!r) return
    document.getElementById('rcTitle').textContent = r.title
    document.getElementById('rcSize').textContent = r.size
    document.getElementById('rcPath').textContent = r.path
    document.getElementById('rcSummary').textContent = r.summary
    document.getElementById('rcCleanupMode').textContent = r.mode

    const badgesEl = document.getElementById('rcBadges')
    badgesEl.innerHTML = ''
    const vChip = document.createElement('span')
    vChip.className = `verdict-chip ${r.safe ? 'verdict-safe' : 'verdict-review'}`
    vChip.textContent = r.verdict
    badgesEl.appendChild(vChip)
    r.flags.forEach((f) => {
      const fc = document.createElement('span')
      fc.className = 'flag-chip'
      fc.textContent = f
      badgesEl.appendChild(fc)
    })

    const tbody = document.getElementById('rcSignals')
    tbody.innerHTML = ''
    r.signals.forEach(([label, val, cls]) => {
      const tr = document.createElement('tr')
      const td1 = document.createElement('td')
      td1.textContent = label
      const td2 = document.createElement('td')
      td2.className = cls
      td2.textContent = val
      tr.appendChild(td1)
      tr.appendChild(td2)
      tbody.appendChild(tr)
    })

    receiptBtns.forEach((b) => {
      b.setAttribute('aria-pressed', String(b.dataset.receipt === key))
    })
  }

  receiptBtns.forEach((btn) => {
    btn.addEventListener('click', () => renderReceipt(btn.dataset.receipt))
  })

  // 3. OS Install Tabs + Clipboard Copy
  const osTabs = Array.from(document.querySelectorAll('.os-tab'))
  osTabs.forEach((tab) => {
    tab.addEventListener('click', () => {
      const target = tab.dataset.os
      osTabs.forEach((t) => t.setAttribute('aria-selected', String(t === tab)))
      ;['macos', 'linux', 'windows'].forEach((os) => {
        const panel = document.getElementById(`panel-${os}`)
        if (panel) panel.hidden = os !== target
      })
    })
  })

  document.querySelectorAll('.copy-btn').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const text = btn.getAttribute('data-copy') || ''
      try {
        await navigator.clipboard.writeText(text)
        btn.textContent = 'Copied'
        window.setTimeout(() => {
          btn.textContent = 'Copy'
        }, 1600)
      } catch {
        btn.textContent = 'Failed'
        window.setTimeout(() => {
          btn.textContent = 'Copy'
        }, 1600)
      }
    })
  })
})()
