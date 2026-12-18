# Gitbot profiles and selected-item actions

## Profiles and source

- A profile connects to a GitLab account across all projects that its token can access. Remove the Project ID field for new and existing profiles. The item selected in the Inbox supplies the exact instance, account, project, resource type, and IID for all GitLab operations. GitLab still enforces token scope and permissions. This does not add a project browser or change which events enter the Inbox.
- Keep existing profiles, credentials, Inbox items, drafts, and delivery history during the database migration. Retain each existing profile's name, repository, branch, and OpenCode settings. Do not merge profiles or discard data based on the old Project ID. Multiple profiles on the same instance/account may still have distinct source settings and share one Inbox and poller; retain the active poller choice where possible.
- In the profile editor, add **Delete profile** with a confirmation naming the profile. Delete only the local profile and its stored token; do not delete shared Inbox history, drafts, exports, source repositories, or anything on GitLab. If another enabled profile remains for the account, it can take over polling. If no profiles remain, show the empty state. Prevent deletion while the profile has an operation in flight.
- **Analyze Source** reads the repository and branch configured on the selected profile, even if the selected issue/MR lives in another project. Show the source repository and branch next to the action, and make clear that this is the repository being checked, not necessarily the GitLab project hosting the item. Keep existing bounded, read-only snapshots and AI disclosure. A local source uses committed content from the named local branch; it does not pull from `origin` or read uncommitted changes. With no source configured, only **Analyze Source** is unavailable.
- Do not silently expand automatic source analysis to additional projects after migration. Pause it until the user re-enables it after reviewing that the selected automation profile's repository can be used for items from any project in the account Inbox. Keep the existing pinned-model requirement and never auto-apply a GitLab mutation.

## Generated results

- Give **Summary**, **Source Analysis**, and **Draft Reply** separate vertically scrollable areas so long output does not expand the entire detail view. Keep the draft editable.
- Each area has a **Copy** button that copies its visible text (including unsaved edits to the draft) to the clipboard without creating a file. Disable **Copy** when there is no text. **Export Markdown** remains available separately.

## GitLab actions on the current item

- Support **Add label**, **Remove label**, and **Assign** on the single selected issue or MR. Do not add multi-selection or bulk updates. These actions do not require source setup, OpenCode, or a reply draft.
- Show the exact target and requested changes before **Accept**. Add/remove only the named labels without replacing unrelated labels. Assign an explicitly selected GitLab user and retain existing assignees; if GitLab cannot represent that change, show the error rather than silently replacing anyone. Do not offer unassign or auto-assign in this change.
- Refresh current metadata before applying changes. If labels or assignees changed after the preview, refresh it and ask the user to confirm again. Show permission or uncertain-delivery errors without automatic retries; refresh the item to verify its state. Do not alter reply-draft or comment-delivery state.

## Verification

- Use local fixtures to verify migration preserves profiles, source settings, and account history, including after deleting the last profile. Verify that source analysis uses the selected profile's repo for a different issue project and reads the specified local branch rather than the working tree.
- Use loopback GitLab fixtures to verify issue and MR routing, exact confirmed changes, stale-preview handling, rejection without permission, and no writes before **Accept**.
- Verify Copy, scrolling, and profile deletion in the desktop UI; use synthetic data without contacting the user's GitLab or model provider.
