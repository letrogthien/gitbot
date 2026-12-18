# Global Inbox Implementation Plan

**Goal:** Receive issue assignments/mentions and merge-request mentions across each connected GitLab account. Match repository and branch only at the source-analysis step.

**Architecture:** GitLab normalizes supported To-Dos with their target kind, project and IID. A shared per-account feed drives GTK notifications and resolves the original target for reads, exports and explicit approval; configured source profiles are resolved separately by project.

**Tech Stack:** Rust, SQLite, GTK4, GitLab To-Do API, local OpenCode V2.

- [x] Normalize issue and merge-request events in `src/gitlab.rs`; test filters, paths and write confirmation with loopback mocks.
- [x] Migrate v1 workspace state to account-level inbox identity in `src/store.rs`; use full `(instance, account, project, kind, iid)` for details. Test legacy pending sends and restart deduplication.
- [x] Route reads and explicit Accept by persisted target in `src/workflow.rs`. Only source analysis needs a project mapping. The first sync imports silently; account-wide AI automation requires a fresh disclosure acknowledgment.
- [x] Share one GTK poller per account and use actual project/kind in inbox rows and notifications. Document the setup and smoke-test the GTK window with a fresh isolated DB.
- [x] Normalize instance URL aliases without dropping conflicting legacy profiles or delivery state. Isolate local OpenCode credentials from Git subprocesses and test Bearer/Basic selection through loopback stubs.
