# Seismograph CLI agent guidance

## UI tests

- Prefer stored `insta` snapshots for complete Ratatui text-buffer assertions.
- Use a fixed terminal size and controlled test data for each snapshot.
- For mouse and keyboard interactions, render the UI, apply the interaction,
  render it again, and snapshot the visible result.
- When behavior changes the visible layout, use the rendered snapshot as the
  behavior assertion.
- Combine related behavior cases into one interaction sequence when each step
  produces a clear UI state. Snapshot each meaningful state.
- Keep a direct state assertion after an interaction only when the state is not
  visible in the text buffer.
- Reuse `test_ui::buffer_text` for text snapshots. See the browser and Help
  interaction tests in `src/commands/monitor/mod.rs` for a complete example.
- Keep separate assertions for behavior that a text snapshot cannot show. This
  includes application state, mouse targets, styles, errors, and cache behavior.
- Do not use opaque fingerprints, large expected-line arrays, or many partial
  string assertions when one full snapshot gives clearer coverage.
- Remove duplicate assertions only when a retained snapshot or test covers the
  same behavior.
- Do not change production behavior or reduce test coverage to simplify a test.

## Mutation and coverage findings

- Do not add a suppression before the mutation or coverage tool reports a real
  finding.
- If a reported UI code path is obscure and a reliable test needs disproportionate
  infrastructure, use the narrowest supported suppression.
- Place the suppression on the reported expression or line. Do not suppress a
  whole function or file for one finding.
- State why a snapshot cannot test the path with reasonable setup.
- Run the reporting tool again to make sure that the suppression is valid.
