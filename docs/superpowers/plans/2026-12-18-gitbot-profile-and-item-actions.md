# Gitbot Profiles and Selected-Item Actions Implementation Plan

**Goal:** Use account-level profiles and a profile-owned source repository, and make generated results and confirmed item edits usable from the details pane.

**Architecture:** Keep account event/detail identity separate from profile identity. Keep mutations separate from reply delivery. GTK snapshots the target and preview, and only invokes the mutation worker after explicit confirmation.

**Tech Stack:** Rust, GTK4, SQLite, Linux Secret Service, GitLab REST API.

## Global Constraints

- Do not contact production or live GitLab for testing. Test with loopback fixtures and synthetic data.
- No multi-selection, automatic GitLab mutation, or checkout/pull for local sources.

## Tasks

- [x] In `src/store.rs` and `src/workflow.rs`, migrate profile identity, preserve historical data, allow profile deletion without reusing keyring IDs, and select source from the active profile. Verify with `cargo test --locked --offline --lib`.
- [x] In `src/gitlab.rs` and `src/workflow.rs`, add exact target metadata edits and stale-preview validation independent of reply delivery. Verify issue/MR routing and no mutation for invalid/stale previews with loopback fixtures.
- [x] In `src/ui.rs`, remove Project ID, add confirmed profile deletion, show source selection, add scrolling/clipboard for generated results, and wire one-item edits through explicit Accept.
- [x] Update `README.md`. Verify formatting, desktop tests, Clippy, and an isolated GTK startup. Build release, verify the artifact, push to the source-control remote, and install it with a numbered backup of the previous launcher.
