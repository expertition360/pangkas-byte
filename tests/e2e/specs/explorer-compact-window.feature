Feature: Compact Explorer window truth
  When every Explorer row fits inside the compact viewport, the reported range,
  the painted rows, and the visible-window selection must agree.

# Source: tests/e2e/tests/explorer-compact-window.spec.ts
Scenario: fitting rows stay fully reported, painted, and selectable
  Given the production application is running with the demo scan
  When the visitor opens the Explorer at a desktop window size
  Then expanding a middle folder reports the first row through the last
  And every painted Explorer row sits inside the visible scroll viewport
  And the scroll position is the clamped painted position, not a requested offset
  When they focus a middle folder with the keyboard
  Then the reported range still starts at the first row
  When they select the visible loaded window
  Then every eligible visible root child is checked while protected personal folders stay unselected
  And the checked window includes the top eligible folder
  When they clear the selection
  Then the reported range is unchanged
  When they select an ancestor folder and focus its included child
  Then the focused details name the selected ancestor
  When they open item details with the explicit Details action
  Then the focused item details and parent deselect action are clear of the cleanup footer
  When they press Escape
  Then focus returns to the included child row
  When they open the same Explorer on a coarse pointer
  Then the parent deselect action offers a coarse-sized hit target
