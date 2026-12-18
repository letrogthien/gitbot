# OpenCode in the Gitbot inbox

When the user opens an issue or merge request, Gitbot discovers the local OpenCode V2 service and loads its model catalog. It does not scan ports or restart an existing service. Explicitly configured loopback endpoints remain a fallback for standalone servers.

The item detail contains a model picker with “OpenCode default” and the text models returned by the detected server. The current selection applies only to the manual Summary, Source and Draft calls launched from that detail; it does not change OpenCode configuration or the profile's existing automatic model. Existing AI automation keeps its pinned model and consent. An automatic action without a pinned model does not pick a provider implicitly.

Only the stateless one-shot API is allowed for generation. The running service's OpenAPI document identifies the supported text route: V2.1.2 exposes `/api/experimental/generate`, while newer specs expose `/api/experimental/generate/text`. Gitbot accepts only those known paths with the `experimental.generate.text` operation ID. Model discovery is read-only. No GitLab or source data is sent for the connectivity test, and no session tools, shell, or filesystem writes are exposed. The test uses an isolated service and a loopback provider stub.
