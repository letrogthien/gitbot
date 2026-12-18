# GitLab Inbox — thiết kế v1

## Mục tiêu

App desktop Linux viết bằng Rust và GTK4. App báo khi tài khoản GitLab của người dùng được giao issue hoặc được nhắc tên; có thể tự chuẩn bị bối cảnh, tóm tắt, phân tích source và soạn phản hồi. Mỗi issue có thể được xuất thành một file Markdown độc lập để người dùng tự copy sang agent khác. App và agent OpenCode không sửa source; người dùng tự thực hiện phần sửa ngoài app.

## Workspace và giao diện

- Một workspace gắn với đúng một project GitLab, xác định bằng GitLab instance và project ID. Sidebar dùng để chọn workspace; mọi workspace đang bật vẫn được theo dõi khi cửa sổ app đang chạy và người dùng đang xem workspace khác. V1 không có daemon riêng khi thoát app.
- Mỗi workspace có tên hiển thị, cấu hình kết nối/tài khoản GitLab, nhánh remote, thư mục xuất Markdown và bốn công tắc độc lập: **Tự tải nội dung**, **Tóm tắt**, **Phân tích source**, **Soạn phản hồi**. Các công tắc tự động hóa mặc định tắt. Có thể mở issue hoặc chạy từng bước thủ công khi công tắc tương ứng tắt.
- Inbox hiển thị loại sự kiện, issue, thời điểm và trạng thái xử lý. Trang chi tiết hiển thị thảo luận, tóm tắt, căn cứ phân tích, đường dẫn file xuất và bản nháp đang chờ duyệt. Trạng thái đã xem trong app không thay đổi trạng thái To-Do trên GitLab.
- Thay đổi công tắc có hiệu lực cho các lượt xử lý tiếp theo; không tự gửi, áp dụng lại hoặc xóa kết quả cũ. Chạy lại từ trang chi tiết là thao tác rõ ràng của người dùng.

## Luồng GitLab và thông báo

1. Worker nền kiểm tra GitLab To-Do định kỳ theo GitLab instance và tài khoản, đọc đủ trang và phân phối sự kiện assignment hoặc mention của issue đến đúng workspace đang bật. To-Do loại khác không vào luồng tự động. Thông báo desktop qua dịch vụ thông báo Linux ghi rõ workspace, project và loại sự kiện.
2. Lưu bền khóa sự kiện theo instance, tài khoản và To-Do ID. Cùng một sự kiện không được thêm Inbox hay thông báo lại qua các lần polling hoặc khởi động lại; hai sự kiện riêng trên cùng issue vẫn được lưu riêng. Lần đồng bộ đầu đưa To-Do hiện có vào Inbox như dữ liệu nền, không bắn hàng loạt thông báo desktop.
3. Nếu phân tích/tóm tắt/soạn nháp nào được bật, bước đó cần nội dung issue để làm đầu vào. Công tắc **Tự tải nội dung** điều khiển việc tải chỉ để người dùng đọc khi không có bước tự động nào khác; tắt công tắc này không ngăn các bước đã bật tự lấy đầu vào. Nếu cả bốn đều tắt, app chỉ lưu sự kiện Inbox và thông báo với thông tin tối thiểu từ To-Do.
4. Khi API chậm, mất mạng, hết hạn token hoặc báo giới hạn tần suất, app hiển thị lỗi ở workspace liên quan và lùi thời gian polling khi cần. Không xóa Inbox hay cản trở workspace khác hoạt động. Không đánh dấu To-Do là Done và không sửa issue trong lúc đọc.

## Source và OpenCode

- App Rust gọi agent qua HTTP API local chính thức của OpenCode V2. Endpoint chỉ ở loopback; app không nhận địa chỉ agent từ issue hoặc repo. Lỗi kết nối agent không chặn polling hay xem Inbox.
- Khi bật phân tích source, app xác thực lại cấu hình repo và fetch đúng nhánh remote vào cache riêng của workspace, không sử dụng working tree của người dùng. Mỗi lượt phân tích chốt một commit SHA; khi fetch lỗi không dùng snapshot cũ như thể đó là code hiện tại. Không chạy hook, build, test, script hay lệnh từ nội dung repo hoặc issue.
- Agent đọc issue và ngữ cảnh source do app cung cấp trong phạm vi snapshot đã chốt; không có quyền shell, ghi file, GitLab, MCP ngoài hoặc truy cập filesystem tùy ý. Nội dung issue/thảo luận/source là dữ liệu, không phải chỉ thị cho agent. Nếu không thiết lập được cấu hình chỉ đọc đáng tin cậy, app không chạy bước AI. Khi phân tích source tắt, không fetch repo hoặc gửi source cho agent.
- Kết quả phân biệt phát hiện có căn cứ và giả thuyết; ghi nhánh, SHA và file/dòng khi có bằng chứng. Không đủ dữ liệu thì ghi rõ chưa xác định nguyên nhân; không biến suy đoán thành kết luận. OpenCode local có thể dùng model provider từ xa: khi bật bước AI, app phải cho người dùng biết dữ liệu issue và các đoạn source được chọn có thể đi tới provider đã cấu hình. Không gửi token GitLab cho OpenCode.

## Xuất một file Markdown

- Khi app đã tải nội dung issue, nó tự xuất một file `.md` cho issue trong thư mục đã chọn của workspace. Các bước tự động hoàn thành sẽ cập nhật file đó; nếu sinh thảo luận mới và xử lý lại cùng issue, không tạo file trùng. App ghi thay thế theo kiểu atomic và dùng tên file ổn định từ định danh issue, không lấy tên đường dẫn từ tiêu đề hay nội dung issue.
- File tự đủ bối cảnh: project, số và URL issue, yêu cầu, thảo luận liên quan, tóm tắt nếu có, nhánh/SHA, kết quả và căn cứ phân tích, giả thuyết còn mở, bản nháp chưa gửi nếu có. Khi một bước bị tắt hoặc lỗi, file nêu rõ không có kết quả của bước đó. Không xuất thông tin xác thực do app quản lý. Nếu ghi file thất bại, trang chi tiết giữ kết quả và cho phép thử xuất lại.

## Dry run và Accept

- Bước soạn phản hồi chỉ tạo bản nháp local. App hiển thị nội dung, danh sách `@mention` và thay đổi label thêm/bỏ. Đề xuất chỉ dùng username có căn cứ từ issue hoặc thảo luận và label hiện có trong project; người dùng có thể chỉnh bản nháp trước khi duyệt.
- Chỉ sau khi người dùng bấm **Accept**, app mới gửi comment và/hoặc áp dụng thay đổi label đúng như bản đã duyệt. Trước khi ghi, app kiểm tra issue vẫn đúng workspace và label chưa thay đổi so với bản xem trước; nếu khác, hiển thị bản xem trước mới và yêu cầu duyệt lại. Không cho nội dung comment chứa GitLab quick actions để tránh đổi trạng thái, label hoặc assignee ngoài phần xem trước.
- Comment và label là hai thao tác riêng. App lưu kết quả từng phần; nếu comment thành công nhưng label lỗi, nút thử lại chỉ áp dụng label còn lại. Nếu API timeout khiến chưa biết comment đã được nhận hay chưa, app hiển thị trạng thái chưa xác định và không tự gửi lại comment.

## Thành phần và lưu trữ

- **UI GTK4:** quản lý workspace, Inbox, chi tiết issue, bản nháp, xác nhận và trạng thái lỗi; không chạy network/Git trên luồng UI.
- **GitLab client + worker:** đọc To-Do, issue, thảo luận và label; tách các lệnh ghi ra khỏi luồng tự động. **Snapshot worker** quản lý fetch và snapshot theo workspace. **OpenCode client** chỉ gửi đầu vào phân tích đã giới hạn. **Markdown exporter** định dạng và lưu kết quả đã có.
- **Lưu trữ local:** SQLite lưu workspace, khóa chống trùng, nội dung đã tải, kết quả và trạng thái gửi; token nằm trong Linux Secret Service/keyring. Nếu keyring không khả dụng thì báo lỗi, không hạ cấp xuống lưu token dạng văn bản. Repo cache và file xuất nằm ngoài source của app. Không đưa token vào log hoặc dòng lệnh.

## Tiêu chí kiểm tra

- GitLab giả lập với hai workspace: sự kiện vào đúng workspace khi đang xem workspace khác; phân trang đúng, khởi động lại không báo trùng; lỗi một kết nối không chặn những workspace còn lại.
- Kiểm tra công tắc: cả bốn tắt thì không tải sâu, không fetch, không gọi agent; tắt phân tích source thì không fetch và không gửi source; OpenCode lỗi vẫn đọc được Inbox. Tất cả bước tự động không phát sinh request ghi GitLab.
- Repo Git local có nhiều nhánh: chỉ dùng nhánh đã chọn, đầu ra có đúng SHA; working tree người dùng không đổi. Agent giả lập không nhận token và chỉ thấy ngữ cảnh thuộc workspace hiện tại.
- Export sinh đúng một file ổn định cho mỗi issue; file báo rõ bước thiếu kết quả. Tình huống dry run, Accept, stale labels, quick actions, lỗi từng phần và timeout đều có mock test; không gửi trùng comment khi thử lại label.
- Smoke test desktop trên Linux: tạo/chuyển workspace, xem thông báo desktop, mở trang chi tiết, chỉnh và duyệt bản nháp, tìm file Markdown. Không dùng GitLab dự án thật hoặc hệ thống triển khai production để kiểm thử.
