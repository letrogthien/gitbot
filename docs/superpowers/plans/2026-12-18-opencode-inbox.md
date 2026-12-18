# OpenCode Inbox Implementation Plan

**Goal:** Discover the local V2 service and select a model per manual issue/MR action.

**Architecture:** Rust reads the local managed-service registration, validates the endpoint/PID with the V2 API, and uses the service's OpenAPI document to select an allowlisted one-shot text route. GTK loads the catalog asynchronously and passes the model selected at click time; an empty ID means the server default.

- [x] Implement local discovery and `GET /api/model` in `src/analysis.rs`; verify against loopback fixtures with authentication and unsafe endpoints rejected.
- [x] Wire `App::opencode_models` and `App::action_with_model` in `src/workflow.rs`; keep automatic model and consent independent.
- [x] Add the GTK model picker in `src/ui.rs` and preserve any hidden legacy automation model when settings are saved.
- [x] Verify desktop build/tests and Xvfb, then smoke-test local V2 with an isolated service and a synthetic prompt, without touching GitLab.

The real OpenCode V2.1.2 smoke used a loopback provider stub with two distinct model IDs. It verified that omitting `model` uses the service default, selecting a model routes to that model instead, and each one-shot call returns the synthetic response. The isolated service was stopped afterward.
