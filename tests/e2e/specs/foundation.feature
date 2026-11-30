Feature: Framework foundation
  The reusable application shows the configured technology foundation.

# Source: tests/e2e/tests/foundation.spec.ts
Scenario: the foundation is ready for product development
  Given the production application is running
  When a visitor opens the foundation page at /foundation
  Then the page identifies the reusable stack
  And the product guide is available from primary navigation
