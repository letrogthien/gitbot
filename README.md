# Gitbot — GitLab Inbox cho Linux

Gitbot là ứng dụng desktop Rust/GTK4 theo dõi To-Do trên toàn bộ tài khoản GitLab: issue được giao hoặc có `@mention`, và Merge Request có `@mention`. MR được giao hoặc có yêu cầu review không nằm trong phạm vi theo dõi. Không cần thêm project để nhận To-Do của project đó. Các công tắc tự động mặc định tắt; Gitbot chỉ theo dõi khi ứng dụng đang chạy và không đánh dấu To-Do đã hoàn tất trên GitLab.

## Chạy trên Linux

Ví dụ trên Ubuntu/Debian (cài các gói hệ thống bằng trình quản lý gói của bạn):

```sh
sudo apt install build-essential pkg-config libgtk-4-dev libdbus-1-dev git
cargo run --locked --features desktop
```

Để thấy GitLab Inbox trong menu ứng dụng và đăng ký app với dịch vụ thông báo desktop, cài binary và desktop entry cho user hiện tại (`~/.local/bin` cần nằm trong `PATH` của phiên desktop):

```sh
cargo build --release --locked --features desktop
install -Dm755 target/release/gitbot "$HOME/.local/bin/gitbot"
install -Dm644 assets/io.gitbot.Desktop.desktop \
  "${XDG_DATA_HOME:-$HOME/.local/share}/applications/io.gitbot.Desktop.desktop"
```

Cần phiên desktop có **Secret Service** (ví dụ GNOME Keyring) để lưu GitLab token; không có chế độ lưu token dạng văn bản. Nếu chỉ đọc, dùng token GitLab có `read_api` và quyền vào project. Gửi comment/đổi label cần scope `api` và quyền tương ứng của người dùng. Dùng project thử nghiệm riêng trước khi cho phép ghi.

1. Kết nối bằng GitLab instance URL và token; mỗi profile theo dõi toàn bộ project mà token có quyền truy cập (không còn trường **Project ID**). Các profile cùng tài khoản trên cùng instance dùng chung Inbox; có thể xóa profile cục bộ qua **Delete profile** (chỉ xóa profile và token trong Secret Service, giữ nguyên Inbox, draft và dữ liệu trên GitLab). Lần đồng bộ toàn tài khoản đầu tiên nhập To-Do hiện có mà không gửi thông báo desktop hàng loạt.
2. Từ Inbox có thể đọc, tóm tắt, soạn nháp và xuất Markdown cho issue hay MR. **Summary**, **Source Analysis** và **Draft Reply** có vùng cuộn riêng kèm nút **Copy** để sao chép nhanh văn bản đang hiển thị (không tạo file). Markdown được phân theo tài khoản, project, loại mục và IID; thư mục mặc định là `~/.local/share/gitbot/exports/`. Không công khai cơ sở dữ liệu cục bộ hoặc file xuất.
3. Để dùng AI, mở **OpenCode V2** hoặc chạy `opencode service start`. Gitbot tự phát hiện dịch vụ cục bộ đang chạy. Trong chi tiết issue/MR, chọn **OpenCode default** hoặc một model cụ thể trước khi bấm **Summarize (AI)**, **Analyze Source (AI)** hoặc **Draft Reply (AI)**. Lựa chọn này không đổi cấu hình OpenCode hay model tự động. Nếu vừa bật OpenCode, bấm **Refresh models**. AI tự động chỉ chạy khi đã đồng ý và profile có model được ghim từ trước.
4. Riêng **Analyze Source (AI)** đọc trực tiếp remote Git và nhánh đã cấu hình trên profile đang chọn (kể cả khi issue/MR thuộc project khác). Với repo cục bộ, Gitbot chỉ đọc commit trên nhánh đã chỉ định mà không pull từ `origin` hay đọc thay đổi chưa commit. Với repo riêng tư, ưu tiên SSH qua agent đã thiết lập; Gitbot không dùng token API GitLab để fetch. Gitbot fetch vào cache bare riêng, không checkout, sửa hay chạy code. Đoạn source gửi đi có giới hạn; kết quả không thay thế việc xác minh nguyên nhân. Không dán token vào URL Git.
5. Với issue hoặc MR đang chọn (sau khi **Load Details**), dùng **Labels & Assign** để thêm/xóa label hoặc gán thêm user GitLab theo ID (giữ nguyên người đang được gán, xem trước và **Accept**, không thay đổi draft). Khi gửi phản hồi, xem hoặc sửa comment và label trước khi bấm **Accept & Send**. Nếu chưa xác định được GitLab có nhận thay đổi hay không, kiểm tra GitLab thủ công; Gitbot không tự gửi lại. Nếu chỉ cập nhật label từ draft lỗi, **Retry Labels** không đăng lại comment.

Nếu dùng OpenCode V2 standalone, có thể đặt địa chỉ [API HTTP](https://opencode.ai/v2/docs/api) loopback dạng số (ví dụ `http://127.0.0.1:4096`) làm dự phòng. Gitbot chỉ dùng địa chỉ này nếu không phát hiện được dịch vụ OpenCode cục bộ. Truyền Bearer token qua `GITBOT_OPENCODE_TOKEN` hoặc mật khẩu HTTP Basic của người dùng `opencode` qua `GITBOT_OPENCODE_PASSWORD`, không đưa vào URL. Gitbot chỉ gọi API tạo văn bản, không mở session agent có shell, filesystem hay MCP tools. OpenCode có thể gửi thảo luận và đoạn source đến **nhà cung cấp model đã cấu hình**; chỉ dùng AI nếu dữ liệu được phép rời máy.

Nếu một tài khoản có nhiều profile, chúng dùng chung Inbox và luân phiên bằng một poller đang bật; khi xóa một profile, profile đang bật khác (nếu còn) sẽ tiếp tục theo dõi. Các cách viết tương đương của URL GitLab dùng cùng Inbox. Khi nâng cấp lên v4, toàn bộ profile, cấu hình repo/nhánh và lịch sử đều được giữ lại, riêng tự động phân tích source được tạm tắt cho đến khi người dùng bật lại. Lần nhập ban đầu không kích hoạt các bước tự động. Nếu hai cấu hình cũ trùng nhau sau khi chuẩn hóa URL, Gitbot dừng nâng cấp và giữ nguyên dữ liệu thay vì tự chọn giữa các bản nháp hoặc trạng thái gửi. Không chạy lại bản cũ hơn trên DB đã nâng cấp.

## Kiểm tra

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --features desktop --all-targets -- -D warnings
```

Thiết kế: [GitLab Inbox v1](docs/superpowers/specs/2026-12-18-gitlab-inbox-design.md), [Global Inbox](docs/superpowers/plans/2026-12-18-global-inbox.md) và [OpenCode V2](docs/superpowers/specs/2026-12-18-opencode-inbox-design.md).
