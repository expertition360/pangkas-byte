Feature: Core cleanup loop
  The scanner walks a volume, classifies items into safe and review
  verdicts, and moves approved items to Trash with one-click restore.

# Source: tests/e2e/tests/core-loop.spec.ts
Scenario: review receipts, clean safely, recover failures, and restore
  Given the production application is running in web preview
  Then the app presents the correct responsive Pangkas Byte brand variant at every window size without third-party builder attribution
  When the visitor opens the How to use guide
  Then the guide explains target selection, review, Trash, restore, and macOS access
  When they return to Scan
  And the visitor starts the demo scan
  Then the dedicated scanning screen shows one simple scan status with the live path, counts, elapsed time, and Cancel without a progress-stage checklist
  And file scanning does not block the application with a modal loader
  When the visitor cancels the demo scan
  Then the scanning screen shows that cancellation is pending until scanning settles
  When they return to Scan again
  Then the cancellation result remains visible with cleanup disabled
  When they start a complete demo scan again from the results workspace
  And they open the guide while scanning
  Then the guide remains usable while the scan continues in the background
  When they return to Scan
  Then the compact results workspace keeps the scan location and scan commands in view
  And the explorer table and treemap share the desktop workspace
  And the Explorer is anchored at the scan root and shows parent folders before their children
  And expanding a folder reveals only its direct children in size order
  And filtering opens matching items directly in a flat largest-first list without expanding parent folders, while the Tree view stays one click away
  And the Explorer explains when scanned contents are omitted from a folder
  And the triage list shows a concise Safety value for the demo items
  And Explorer rows present Name, Safety, Size, and Cleanup estimate on one line
  And the Explorer shows logical Size and Cleanup est. values in separate aligned columns
  When they request item details for the focused row from the keyboard
  Then the details expose the full path and reason and Escape returns focus to the row
  And Explorer rows continue through a bounded scroll window without pagination controls
  And the treemap shows the nested demo folders
  And the directory visualization opens in Rings view and switches cleanly between Rings and Treemap modes
  And the treemap does not show per-tile selection controls and directs selection to Explorer
  And the workspace stacks deliberately at tablet and mobile widths without page-level horizontal scrolling
  And the cleanup action footer stays visible at the bottom of the viewport in light and dark themes
  When they use the keyboard to open a folder in the treemap and return to its parent
  Then the treemap location follows both navigation actions
  And focus remains on a meaningful treemap control after navigation completes
  When they open a folder from the treemap
  Then the Explorer reveals and focuses the matching folder row
  And opening and closing folders does not change the cleanup totals
  When they select the loaded Explorer window
  Then only the visible loaded window enters the cleanup selection
  When they select all matching results
  Then the cleanup scope names the active filter and remains selected when the view filter changes
  When they clear the cleanup selection
  Then no cleanup items remain selected
  When they select an ancestor and its nested cleanup item through Explorer
  Then the nested item is checked and clearly included through the selected ancestor
  And the focused item details name that ancestor
  And a partially selected folder is shown as mixed without promoting context-only rows
  And the Explorer warns that selected folders include contents hidden by filters
  And the focused item details offer a direct action to deselect its ancestor
  When they use that ancestor action
  Then the ancestor and its included descendants leave the cleanup selection
  When they select the ancestor again
  Then the cleanup selection contains only the non-overlapping ancestor
  And the selected cleanup total uses the estimated cleanup values
  When they open the focused item's receipt from the keyboard
  Then the receipt identifies the full path and deletion cost and returns focus when closed
  When they select safe items and open the review screen
  Then the review groups the batch by category and shows its cleanup estimate
  And review items continue through a bounded scroll window without pagination controls
  And the review total and estimated bytes remain unchanged while the window moves
  And Home and End reach the first and last review item without changing the review totals
  When a review window fails to load
  Then the review shows a contextual retry action without leaving the application blocked
  When they retry the review window
  Then the review window loads and its totals remain unchanged
  And focus moves to the review heading when the initiating control is no longer present
  When they confirm moving the batch to Trash
  Then a Cleanup receipt states items were moved to Trash rather than erased
  And refreshed results are available without replacing the report
  When cleanup spans multiple review windows and a later window cannot be prepared
  Then the report identifies the cleanup as partial
  And completed windows remain available for one-click restore
  And later windows are not mutated
  When the cleanup report contains more failures than it can list
  Then the report shows the total failure count
  And it states that the visible failure list is incomplete
  When they select a Review-first item and open its cleanup review
  Then the review keeps permanent deletion unavailable and offers Trash
  When its demo Trash attempt fails
  Then a Cleanup receipt retains the failed item and offers Retry failed
  When the refreshed results no longer authorize that failed item
  Then Retry failed is unavailable with a clear stale-results message
  When they retry the failed item
  Then the report states that the item moved to Trash
  When they choose restore last cleanup
  Then the report states how many items were restored
  And refreshed results contain the restored item
  When they start the same scan again from results
  Then a fresh result replaces the previous scan without reloading the app
  When they go back to the start
  Then the target picker is ready for another scan
