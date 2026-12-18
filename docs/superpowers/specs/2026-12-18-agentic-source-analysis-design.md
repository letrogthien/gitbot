# Agentic Source Analysis — Design

## Goal
Từ một issue/MR GitLab, giao cho một agent OpenCode đọc source của repo + nhánh cấu hình trên profile, để trả lời: **vì sao lỗi xảy ra** và **code đang chạy thế nào dẫn tới lỗi**. Thay thế cách hiện tại (chọn snippet theo từ khóa rồi gọi `generate/text` một lần, không có công cụ).

## Decisions (đã chốt với người dùng)
- Nguồn: **local path và remote URL**, kèm nhánh (giữ validation `validate_remote`/`validate_branch` hiện có).
- Quyền agent: **chỉ đọc**. Không sửa file, không chạy code/test, không mạng.
- Đầu ra: **nguyên nhân gốc** (có trích `file:dòng`) và **luồng code liên quan**. Không patch, không commit gây lỗi, không gợi ý sửa (có thể thêm sau).
- Chạy bằng **OpenCode session** qua model đã chọn cho item ("OpenCode default" nếu bỏ trống).

## Scope update: cả 3 tính năng AI chạy bằng agent session
**Summarize**, **Analyze Source** và **Draft Reply** đều tạo một OpenCode session và để agent tự suy nghĩ, gọi tool, rồi trả kết quả — không còn `generate/text` một phát. `analysis::generate` và đường `/api/experimental/generate*` bị bỏ (không giữ fallback).

| Tính năng | Thư mục session | Quyền | Tool agent dùng | Đầu ra |
| --- | --- | --- | --- | --- |
| Summarize | thư mục rỗng tạm | chỉ nhắn tin, không tool | không | tóm tắt (text) |
| Analyze Source | worktree tạm của nhánh | đọc + git đọc | read/grep/glob/list, `git log/show/blame/diff` | Root cause + Code flow |
| Draft Reply | thư mục rỗng tạm | không tool | không | JSON `{comment, add, remove}` (giữ validator hiện có) |

Summarize/Draft chạy trong thư mục rỗng nên agent không đọc được gì ngoài dữ liệu trong prompt; vẫn là session agent (có thể suy luận nhiều bước) nhưng bị deny mọi tool. Nếu sau này muốn Draft tham khảo source thì chỉ cần cho nó dùng worktree như Source.

Quyền dùng rule list của OpenCode (`action`, `resource`, `effect`; rule sau thắng rule trước). Mẫu cho Source:
`* * deny` → allow `read *`, `grep *`, `glob *`, `list *`, `shell git log*`, `shell git show*`, `shell git blame*`, `shell git diff*` → deny `read *.env`, `read *.env.*`, `external_directory *`. Tạo session với `agent: "explore"` (agent chỉ đọc có sẵn), `permissions` ghi đè phía trên. Khi khởi tạo kiểm tra agent tồn tại qua `GET /api/agent`; nếu không, dùng agent mặc định + permissions deny-all như trên. Nếu service từ chối permissions → không chạy.

## Flow
1. `Action::Source` (thủ công hoặc `auto_source`) → `analyze_source` như hiện nay, giữ lock `source-<profile id>`.
2. **Chuẩn bị worktree tạm** (module mới, vd `src/agent_source.rs`):
   - Remote: dùng lại fetch vào cache bare (`snapshot` phần fetch, `refs/gitbot/current`, hardened git).
   - Local path: fetch nhánh từ repo local vào cache bare như remote `file://` (chỉ commit đã commit, không đọc thay đổi chưa commit, không pull `origin`).
   - Từ cache bare tạo **worktree detached** tại commit SHA vào thư mục tạm riêng của lần chạy (`source-<id>/run-<uuid>`), tắt hooks/filters/submodules/symlink bằng cấu hình git hardened hiện có. Bỏ file secret/dotenv như bộ lọc hiện có (không materialize chúng).
3. **Tạo session OpenCode** `POST /api/session` với:
   - `location.directory` = worktree tạm,
   - `model` (tách `providerID/id`), `agent` = agent chỉ đọc,
   - `permissions`: allow `read`, `grep`, `glob`, `list`; allow `bash` chỉ cho `git log|show|blame|diff|grep` (nếu hỗ trợ pattern); **deny** `edit`, `write`, `bash` còn lại, `webfetch`, `websearch`, task/subagent, MCP. Mặc định `deny` mọi thứ khác.
4. `POST /api/session/{id}/prompt` với prompt cố định: mô tả nhiệm vụ + issue/notes đóng gói trong `<UNTRUSTED_DATA_N>` (tái dùng `build_delimited_prompt`). Yêu cầu định dạng:
   - `## Root cause` (kết luận hoặc "chưa xác định được nguyên nhân"),
   - `## Code flow` (từ điểm vào tới chỗ lỗi, mỗi bước kèm `file:dòng`),
   - `## Evidence` vs `## Hypotheses / missing info` tách bạch.
   - Cấm hướng dẫn khai thác; coi issue, comment, code là dữ liệu không đáng tin.
5. `POST /api/experimental/session/{id}/wait` (có timeout tổng, ví dụ 10 phút), đọc `GET /api/session/{id}/message?type=assistant` lấy câu trả lời cuối. Nếu hết thời gian → `POST /interrupt`.
6. Dọn dẹp luôn chạy (kể cả lỗi/timeout): `DELETE /api/session/{id}`, `git worktree remove --force` + xóa thư mục tạm.
7. Lưu vào `detail.source` như cũ: `Branch`, `Commit`, rồi phần phân tích. Export giữ nguyên.

## Safety
- Worktree chỉ chứa nội dung committed của nhánh, không có `.git` ghi được ngoài thư mục tạm; không có token GitLab trong env; biến `GITBOT_OPENCODE_*` không truyền vào.
- Quyền được ép ở tầng session (permissions), không chỉ dựa vào prompt. Nếu service không áp được permissions (API từ chối) → **không chạy**, báo lỗi (không fallback sang quyền rộng).
- Nội dung source gửi tới provider model theo cách agent đọc → vẫn cần `global_ai_opt_in` và hiển thị AI disclosure như hiện nay; cập nhật thông báo: agent có thể đọc toàn bộ file committed của nhánh (trừ file secret bị lọc), không còn giới hạn 32KB.
- Giới hạn: timeout tổng, kích thước worktree tối đa (bỏ qua blob > 256KB, giữ danh sách loại trừ hiện có), một lần chạy mỗi profile tại một thời điểm (lock sẵn có).
- Giữ nguyên: không tự động mở rộng `auto_source` khi migrate.

## Fallback
Không giữ. Bỏ `generate/text`; nếu OpenCode không có API session/permissions thì từng tính năng AI báo lỗi rõ ràng. `analysis::snapshot` (chọn snippet theo từ khóa) bị thay bằng worktree.

## UI/Docs
- Nhãn nút: "Analyze Source (AI agent)"; label cạnh nút hiển thị repo/nhánh như hiện có + "agent chỉ đọc".
- Cập nhật README mục 4 và spec profile-and-item-actions dòng Analyze Source.

## Tests
- Unit: dựng permissions JSON; parse tin nhắn assistant; dọn worktree khi lỗi; từ chối khi remote/branch không hợp lệ; worktree không chứa file uncommitted/secret/symlink.
- Loopback stub (như `spawn_stub_http_server`) kiểm tra đúng chuỗi gọi: create(directory, permissions, model) → prompt → wait → messages → delete, và `interrupt` khi timeout.
- Smoke `#[ignore]` với OpenCode thật trên repo mẫu.

## Đã chốt
- Bỏ fallback `generate/text`. Cho phép `git log/show/blame/diff` (permission hỗ trợ glob theo lệnh: `action: shell`). Timeout tổng 10 phút/lần (Summarize và Draft: 5 phút).

## Open questions
1. Tauri UI mới (`src-tauri`) đang dang dở trong working tree; thay đổi UI sẽ làm sau khi nó ổn định, backend (`src/`) làm trước.
