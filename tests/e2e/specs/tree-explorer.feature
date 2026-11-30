Feature: Large Explorer boundaries
  The Explorer keeps hierarchy, navigation, loading, and receipts truthful when
  a result set is larger than one response page.

# Source: tests/e2e/tests/tree-explorer.spec.ts
Scenario: navigate and load a large hierarchy without losing context
  Given the production application is running with a large synthetic scan
  When the visitor opens the Explorer
  Then Explorer rows render as compact single-line rows with aligned Size and Cleanup values
  And the scan root is counted without the root row in the visible range
  And the root, matching context folders, and view-only files stay distinct in rows and item details
  And only focused items that can open a receipt offer the receipt action
  And files outside the cleanup candidate list explain their view-only state in item details
  And leaves and the root offer no expander
  And fully represented folders do not show omission warnings
  And the expanded root supports keyboard navigation to its first child
  When they activate a folder in Explorer
  Then the treemap focuses that folder without changing the cleanup selection
  When they expand a folder in Explorer
  Then expanding a folder keeps the cleanup selection current without reloading the full selection
  When they reveal a folder beyond the first result page
  Then the Explorer loads and focuses that folder at its logical position
  And a superseding reveal does not cancel the newer reveal target
  When they move through the hierarchy with the keyboard
  Then navigation crosses response-page and virtual-window boundaries
  And parent and first-child navigation remains available across boundaries
  And Home and End focus the actual first and last rows
  When they request item details for the focused row from the keyboard
  Then the details show the full path, reason, and inclusion source, and Escape returns focus to the row
  When visible rows straddle a delayed response-page boundary
  Then the bounded viewport fills without another scroll
  When the hierarchy changes while a page is loading
  Then the current identity wins without blanking or showing stale rows
  When they switch to a targeted safety or flag filter
  Then matching items appear directly in a flat largest-first list without expanding ancestor folders
  And focused items in the flat list can jump directly to their folder location in the Tree view
  And switching to the Tree view keeps filtered context ancestors expandable
  When they select all matching Safe to clean items and scroll past the first response page
  Then newly loaded Safe to clean rows remain selected across page boundaries
  And deselecting one Safe to clean root marks select-all as mixed while keeping other scrolled rows selected
  And clearing select-all deselects every Safe to clean item across all pages
  When a current page fails to load
  Then the Explorer offers a local retry without leaving the application blocked
  When they activate a folder inside an expanded ancestor, then collapse that ancestor
  Then the ancestor stays collapsed after the asynchronous work settles
  And the treemap re-roots to the collapsed ancestor and shows the activated folder as a child cell
  And a descendant map response that arrives later cannot reopen the collapsed branch
  And the Explorer keeps focus on the collapsed ancestor
  And the cleanup selection status stays unchanged
