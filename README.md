# Gitbot — GitLab Inbox cho Linux

Gitbot là ứng dụng desktop Rust/GTK4 theo dõi issue GitLab được giao hoặc `@mention`. Một workspace gắn với một project. Các công tắc tải nội dung, tóm tắt, phân tích source và soạn comment đều mặc định tắt. Gitbot chỉ theo dõi khi cửa sổ ứng dụng đang chạy và không đánh dấu To-Do đã hoàn tất trên GitLab.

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

1. Thêm workspace bằng GitLab instance URL, **Project ID dạng số**, và token. Chọn thư mục xuất nếu muốn. Lần đồng bộ đầu tải các To-Do hiện có nhưng không bắn thông báo hàng loạt.
2. Có thể đọc thủ công từ Inbox. Mỗi issue đã tải có một file `.md` ổn định trong thư mục con `workspace-<id>`; mặc định ở `~/.local/share/gitbot/exports/`. Nội dung issue, thảo luận và kết quả được lưu cục bộ: không công khai thư mục dữ liệu hoặc file xuất.
3. Để dùng AI, cấu hình **OpenCode V2** đang chạy với [API HTTP](https://opencode.ai/v2/docs/api) trên địa chỉ loopback dạng số (ví dụ `http://127.0.0.1:4096`) và model đã kết nối (`provider/model`). Nếu API yêu cầu Bearer token, truyền token lúc khởi chạy Gitbot qua biến môi trường `GITBOT_OPENCODE_TOKEN`, không đưa vào URL. Tích hợp dùng endpoint tạo văn bản một lần, không mở session agent có shell, filesystem hay MCP tools. OpenCode có thể gửi nội dung issue và đoạn source đến **model provider đã cấu hình**; chỉ bật nếu dữ liệu được phép rời máy.
4. Để phân tích source, chọn remote Git và nhánh. Với repo riêng tư, ưu tiên SSH qua agent đã thiết lập; Gitbot không dùng token API GitLab để fetch. Gitbot fetch vào cache bare riêng, không checkout hay chạy code. Đoạn source gửi đi có giới hạn; kết quả không thay thế việc xác minh nguyên nhân. Không dán token vào URL Git.
5. Xem hoặc sửa comment và label trước khi bấm **Accept**. Nếu chưa xác định được GitLab có nhận comment hay không, kiểm tra GitLab thủ công; Gitbot không tự gửi lại. Nếu chỉ cập nhật label lỗi, **Retry labels** không đăng lại comment.

## Kiểm tra

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --features desktop --all-targets -- -D warnings
```

Thiết kế: [GitLab Inbox v1](docs/superpowers/specs/2026-12-18-gitlab-inbox-design.md).
