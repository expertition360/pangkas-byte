Feature: Cleaning depth presets
  The pick screen offers three named cleaning depths. Choosing one sets the
  staleness and large-file thresholds shown under Advanced, and the chosen
  depth drives the next scan.

# Source: tests/e2e/tests/settings.spec.ts
Scenario: presets and custom advanced thresholds remain truthful
  Given the production application is running in web preview
  Then the Standard preset is preselected
  And the Home folder target is preselected
  And the Advanced staleness input shows 90 days
  When the visitor selects the Deep clean preset
  Then the Advanced staleness input shows 30 days
  And the Advanced large-line input shows 25 MB
  When they select the Quick look preset
  Then the Advanced staleness input shows 180 days
  When they enter custom Advanced thresholds
  Then no named preset remains selected
