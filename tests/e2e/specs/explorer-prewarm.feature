Feature: Explorer cache warmup
  The Explorer warms bounded immutable branches in the background so browsing
  stays local, non-blocking, and free of repeated worker queries.

# Source: tests/e2e/tests/explorer-prewarm.spec.ts
Scenario: prefetched Explorer branches stay warm without blocking browsing
  Given the production application is running with a large synthetic scan
  When the visitor opens the Explorer
  Then Explorer rows render as compact single-line rows
  And the initial warmup fetches a bounded set of immutable tree pages
  When they hover a largest visible folder and expand it
  Then the expand consumes the warmed branch without new immutable page queries
  And collapsing and reopening that folder adds no immutable page queries
  And no full application loader appears while hovering, expanding, or collapsing
  When they expand a folder that was neither warmed nor hovered
  Then the Explorer fetches that branch
  And collapsing and reopening it uses the cached branch
  When they change the cleanup selection
  Then immutable tree pages are not fetched again
  And the focused details of an included child offer the parent deselect action
  When they open the same Explorer on a coarse pointer
  Then Explorer rows render at the coarse-pointer height
  When they open the same Explorer on a constrained low-end device
  Then the initial warmup stays strictly minimal without speculative page churn
  And keyboard navigation and folder expansion remain responsive without blocking the application or causing horizontal page overflow
