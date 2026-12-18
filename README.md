# Gitbot — GitLab Inbox cho Linux

Gitbot là ứng dụng desktop Rust + **Tauri v2** (React/TypeScript/Vite) theo dõi To-Do trên toàn bộ tài khoản GitLab: issue được giao hoặc có `@mention`, và Merge Request có `@mention`. MR được giao hoặc có yêu cầu review không nằm trong phạm vi theo dõi. Không cần thêm project để nhận To-Do của project đó. Các công tắc tự động mặc định tắt; Gitbot chỉ theo dõi khi ứng dụng đang chạy và không đánh dấu To-Do đã hoàn tất trên GitLab.

## Thông báo & Floating Popup mới

- **Floating Popup + OS Notification**: Khi có To-Do mới, Gitbot hiển thị cửa sổ popup nổi ở góc màn hình (luôn nổi trên cùng, không chiếm focus) kèm thông báo desktop của hệ điều hành.
- **Thao tác nhanh trên Popup**: **Open in Inbox** (mở và focus cửa sổ chính tới đúng To-Do), **Open GitLab** (mở trực tiếp trên trình duyệt), **Dismiss**, **Dismiss all**, và **Snooze 30m**.
- **Tạm dừng khi di chuột & gom nhóm**: Thanh đếm ngược tự ẩn sẽ tạm dừng khi rê chuột vào popup; nhiều To-Do mới đến cùng lúc được gom vào tối đa 4 thẻ hiển thị kèm chỉ báo các mục còn lại trong **Notification Center**.
- **Notification Center**: Bấm nút **Alerts** trên thanh công cụ để xem lịch sử thông báo, thử nghiệm với **Test Popup**, chọn chế độ hiển thị (**Popup + OS**, **Popup Only**, **OS Only**, **Off**), góc màn hình (**Bottom Right** / **Top Right**), thời gian tự ẩn và **Snooze / Do Not Disturb** (15m / 30m / 1h / 4h).

## Chạy trên Linux

Ví dụ trên Ubuntu/Debian (cài các gói hệ thống cho Tauri v2, Node.js và Secret Service):

```sh
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev librsvg2-dev libayatana-appindicator3-dev libdbus-1-dev libssl-dev git
npm install
npm run tauri dev
```

Để build bản release và cài desktop entry cho user hiện tại (`~/.local/bin` cần nằm trong `PATH` của phiên desktop):

```sh
npm run tauri build
install -Dm755 src-tauri/target/release/gitbot-desktop "$HOME/.local/bin/gitbot-desktop"
install -Dm644 assets/io.gitbot.Desktop.desktop \
  "${XDG_DATA_HOME:-$HOME/.local/share}/applications/io.gitbot.Desktop.desktop"
```

Cần phiên desktop có **Secret Service** (ví dụ GNOME Keyring) để lưu GitLab token; không có chế độ lưu token dạng văn bản. Nếu chỉ đọc, dùng token GitLab có `read_api` và quyền vào project. Gửi comment/đổi label cần scope `api` và quyền tương ứng của người dùng. Dùng project thử nghiệm riêng trước khi cho phép ghi.

1. Kết nối bằng GitLab instance URL và token; mỗi profile theo dõi toàn bộ project mà token có quyền truy cập (không còn trường **Project ID**). Các profile cùng tài khoản trên cùng instance dùng chung Inbox; có thể xóa profile cục bộ qua **Delete Profile** (chỉ xóa profile và token trong Secret Service, giữ nguyên Inbox, draft và dữ liệu trên GitLab). Lần đồng bộ toàn tài khoản đầu tiên nhập To-Do hiện có mà không gửi thông báo desktop hàng loạt.
2. Từ Inbox có thể đọc, tóm tắt, soạn nháp và xuất Markdown cho issue hay MR. **Summary**, **Source Analysis** và **Draft Reply** có vùng cuộn riêng kèm nút **Copy** để sao chép nhanh văn bản đang hiển thị (không tạo file). Markdown được phân theo tài khoản, project, loại mục và IID; thư mục mặc định là `~/.local/share/gitbot/exports/`. Không công khai cơ sở dữ liệu cục bộ hoặc file xuất.
3. Để dùng AI, mở **OpenCode V2** hoặc chạy `opencode service start`. Gitbot tự phát hiện dịch vụ cục bộ đang chạy. Trong chi tiết issue/MR, chọn **OpenCode default** hoặc một model cụ thể trước khi bấm **Summarize (AI)**, **Analyze Source (AI)** hoặc **Draft Reply (AI)**. Cả 3 tác vụ đều chạy qua **OpenCode agent session** (không dùng một-lần `generate/text`) và luôn dọn session sau khi xong (tự ngắt khi quá thời hạn: 5 phút cho Summarize/Draft, 10 phút cho Analyze Source). Riêng Summarize và Draft chạy trong thư mục rỗng tạm và bị chặn toàn bộ tool. Lựa chọn model không đổi cấu hình OpenCode hay model tự động. Nếu vừa bật OpenCode, bấm **Refresh models**. AI tự động chỉ chạy khi đã đồng ý và profile có model được ghim từ trước.
4. Riêng **Analyze Source (AI)** đọc trực tiếp remote Git và nhánh đã cấu hình trên profile đang chọn (kể cả khi issue/MR thuộc project khác). Với repo cục bộ, Gitbot chỉ đọc commit trên nhánh đã chỉ định mà không pull từ `origin` hay đọc thay đổi chưa commit. Với repo riêng tư, ưu tiên SSH qua agent đã thiết lập; Gitbot không dùng token API GitLab để fetch. Gitbot fetch vào cache bare riêng rồi tạo một **worktree tạm chỉ đọc** tại commit của nhánh (tắt hooks/filters/symlinks/submodules, không materialize file secret/dotenv hay blob > 256KB) và xóa worktree sau khi xong. Agent chỉ có quyền đọc (`read`/`grep`/`glob`/`list` và `git log/show/blame/diff`), không sửa file, không chạy code hay truy cập mạng; nếu OpenCode không áp được permissions thì tác vụ báo lỗi ngay. Agent có thể đọc toàn bộ file committed trên nhánh (trừ các file bị lọc) thay vì đoạn trích 32KB cố định; kết quả (`Root cause`, `Code flow`, `Evidence`) không thay thế việc xác minh nguyên nhân. Không dán token vào URL Git.
5. Với issue hoặc MR đang chọn (sau khi **Load Details**), dùng **Labels & Assign** để thêm/xóa label hoặc gán thêm user GitLab theo ID (giữ nguyên người đang được gán, xem trước và **Accept**, không thay đổi draft). Khi gửi phản hồi, xem hoặc sửa comment và label trước khi bấm **Accept & Send**. Nếu chưa xác định được GitLab có nhận thay đổi hay không, kiểm tra GitLab thủ công; Gitbot không tự gửi lại. Nếu chỉ cập nhật label từ draft lỗi, **Retry Labels** không đăng lại comment.

Nếu dùng OpenCode V2 standalone, có thể đặt địa chỉ [API HTTP](https://opencode.ai/v2/docs/api) loopback dạng số (ví dụ `http://127.0.0.1:4096`) làm dự phòng. Gitbot chỉ dùng địa chỉ này nếu không phát hiện được dịch vụ OpenCode cục bộ. Truyền Bearer token qua `GITBOT_OPENCODE_TOKEN` hoặc mật khẩu HTTP Basic của người dùng `opencode` qua `GITBOT_OPENCODE_PASSWORD`, không đưa vào URL. Các session agent luôn bị ép quyền ở mức session (chặn toàn bộ tool với Summarize/Draft; chỉ đọc + lệnh `git` chỉ đọc trên worktree tạm với Analyze Source, không dùng MCP hay truy cập ngoài thư mục). OpenCode có thể gửi thảo luận và nội dung các file committed mà agent đọc đến **nhà cung cấp model đã cấu hình**; chỉ dùng AI nếu dữ liệu được phép rời máy.

Nếu một tài khoản có nhiều profile, chúng dùng chung Inbox và luân phiên bằng một poller đang bật; khi xóa một profile, profile đang bật khác (nếu còn) sẽ tiếp tục theo dõi. Các cách viết tương đương của URL GitLab dùng cùng Inbox. Khi nâng cấp lên v4, toàn bộ profile, cấu hình repo/nhánh và lịch sử đều được giữ lại, riêng tự động phân tích source được tạm tắt cho đến khi người dùng bật lại. Lần nhập ban đầu không kích hoạt các bước tự động. Nếu hai cấu hình cũ trùng nhau sau khi chuẩn hóa URL, Gitbot dừng nâng cấp và giữ nguyên dữ liệu thay vì tự chọn giữa các bản nháp hoặc trạng thái gửi. Không chạy lại bản cũ hơn trên DB đã nâng cấp.

## GitHub Actions CI & Release

Workflow `.github/workflows/ci-release.yml` tự động chạy trên `ubuntu-24.04`:
- Mọi **PR / push lên `main`**: kiểm tra `cargo fmt`, `cargo test`, `cargo clippy`, `npm run build` và build artifact `.deb`, `.AppImage`, binary `gitbot-desktop` trong tab **Actions**.
- Khi push tag dạng `v*` (ví dụ `git tag v0.1.0 && git push origin v0.1.0`): tự động tạo **GitHub Release** kèm file `.deb` và `.AppImage`.

## Kiểm tra

```sh
cargo fmt --check
cargo test --locked
npm run build
cargo test --manifest-path src-tauri/Cargo.toml --locked
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

Thiết kế: [GitLab Inbox v1](docs/superpowers/specs/2026-12-18-gitlab-inbox-design.md), [Global Inbox](docs/superpowers/plans/2026-12-18-global-inbox.md) và [OpenCode V2](docs/superpowers/specs/2026-12-18-opencode-inbox-design.md).
