<div align="center">

<img src="docs/images/icon.png" width="128" height="128" alt="Owl">

# Owl

**Gỡ ứng dụng Mac tận gốc. Dọn dẹp. Biết thứ gì chiếm dung lượng và thứ gì làm máy chậm.**<br>Ứng dụng native và công cụ dòng lệnh trong một, viết bằng Rust.

[![CI](https://github.com/minhtrii31/owl/actions/workflows/ci.yml/badge.svg)](https://github.com/minhtrii31/owl/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/minhtrii31/owl?color=2f7bf6)](https://github.com/minhtrii31/owl/releases/latest)
[![macOS 27+](https://img.shields.io/badge/macOS-27%2B-black?logo=apple)](#cài-đặt)
[![Rust](https://img.shields.io/badge/Rust-2024-b7410e?logo=rust&logoColor=white)](docs/development.md)
[![GPL 3.0](https://img.shields.io/badge/license-GPL--3.0-green)](LICENSE)

[English](README.md) · **Tiếng Việt**

[Tải về](https://github.com/minhtrii31/owl/releases/latest/download/Owl.dmg) · [Dòng lệnh](docs/cli.md) · [An toàn](docs/safety.md) · [Lịch sử thay đổi](CHANGELOG.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/uninstaller-dark.png">
  <img src="docs/images/uninstaller.png" alt="Owl hiển thị mọi thứ thuộc về một ứng dụng">
</picture>

## Vì sao chọn Owl

- **Luôn có bằng chứng.** Mỗi tệp Owl tìm thấy đều ghi rõ vì sao nó thuộc về ứng dụng đó. Tệp chỉ trùng tên vẫn được liệt kê nhưng không bao giờ được chọn sẵn.
- **Tự kiểm tra lại.** Gỡ xong, Owl tìm lại từ đầu và báo những gì còn sót.
- **Luôn quay lại được.** Tệp đã xóa nằm trong Thùng rác, và Lịch sử đưa chúng trở lại cùng ngày tháng, chủ sở hữu và quyền truy cập.
- **Không làm phiền bạn.** Không theo dõi, không tài khoản, không "tăng tốc RAM". Owl chỉ lên mạng để tìm phiên bản mới: của các ứng dụng khi bạn yêu cầu, và của chính Owl theo lịch bạn cho phép.

## Tính năng

| | |
| --- | --- |
| **Gỡ cài đặt** | Tìm và xóa mọi thứ thuộc về một ứng dụng. Đặt lại ứng dụng, gỡ nhiều ứng dụng cùng lúc, nhận ứng dụng kéo thả vào cửa sổ. |
| **Tệp còn sót** | Dữ liệu của những ứng dụng không còn được cài. |
| **Theo dõi cài đặt** | Ghi lại những gì một bản cài tạo ra để sau này gỡ mà không phải đoán. |
| **Cập nhật** | Tìm bản mới khi bạn yêu cầu: cho ứng dụng từ Homebrew, App Store, GitHub, ứng dụng có nguồn riêng và ứng dụng bạn cài tay. Cho biết sẽ liên hệ máy chủ nào và họ biết được gì. Có thể bỏ qua một phiên bản hoặc một ứng dụng. |
| **Dọn dẹp** | Bộ nhớ đệm, nhật ký, bộ cài cũ, tệp thừa của lập trình viên và Thùng rác. Mỗi nhóm đều giải thích điều gì xảy ra nếu bạn xóa. Có thể tự dọn hằng ngày hoặc hằng tuần, chỉ với những gì chắc chắn. |
| **Ổ đĩa** | Bản đồ và danh sách của bất kỳ thư mục nào, tệp lớn và cũ, tệp trùng lặp, dung lượng có thể thanh lọc và ảnh chụp nhanh. |
| **Dự án** | Kết quả build có thể tạo lại. |
| **Tổng quan** | CPU, GPU, bộ nhớ, ổ đĩa, mạng, nhiệt độ, điện năng và pin. Bấm vào một thẻ để xem chi tiết, tới từng nhân và từng cảm biến. Cảnh báo là tùy chọn. |
| **Thanh menu** | Những con số bạn chọn, dạng nhỏ hoặc kèm biểu tượng, một màu hoặc nhiều màu. Mỗi số mở ra một bảng có biểu đồ năm phút gần nhất, từng nhân, từng cảm biến nhiệt, quạt và thứ dùng nhiều nhất. Nút **Giữ thức** nằm ở cuối mọi bảng. |
| **Quá trình** | Mỗi ứng dụng dùng bao nhiêu lúc này, hôm nay và trong 7 ngày: trung bình, cao nhất, khi chạy nền, khi tắt màn hình hay khi dùng pin. |
| **Tối ưu** | Cho biết bộ xử lý, bộ nhớ, nhiệt độ, ổ đĩa và pin có bình thường không, hoặc cái gì không ổn và nên làm gì. Liệt kê những gì đang chạy và gợi ý cài đặt tiết kiệm điện. Không tự thay đổi gì. |
| **Touch Bar** | Dành cho MacBook Pro có Touch Bar: giữ thanh ở độ sáng bạn chọn thay vì mờ dần, và giúp xử lý khi thanh bị đen hoặc bị treo. |
| **Khởi động, Bảo trì, Lịch sử** | Mục đăng nhập và mục chạy nền, các tác vụ bảo trì còn tác dụng, và mọi việc Owl đã làm, có thể hoàn tác. |

<table>
  <tr>
    <td width="50%"><img src="docs/images/overview.png" alt="Trang Tổng quan với CPU, bộ nhớ, GPU và ổ đĩa"></td>
    <td width="50%"><img src="docs/images/disk.png" alt="Bản đồ một thư mục ở trang Ổ đĩa"></td>
  </tr>
  <tr>
    <td align="center"><b>Tổng quan</b><br>Máy Mac đang làm gì ngay lúc này</td>
    <td align="center"><b>Ổ đĩa</b><br>Thứ gì chiếm dung lượng, dạng bản đồ và danh sách</td>
  </tr>
</table>

<div align="center">

<img src="docs/images/panel.png" width="360" alt="Bảng trên thanh menu với biểu đồ CPU, GPU, bộ nhớ, nhiệt độ, mạng và điện năng">
<img src="docs/images/panel-cpu.png" width="360" alt="Bảng CPU với từng nhân và từng cảm biến nhiệt">

</div>

<img src="docs/images/clean.png" alt="Trang Dọn dẹp với các nhóm tệp và lời giải thích">

<sub>Ảnh chụp dùng giao diện tiếng Anh. Owl có đầy đủ tiếng Việt: chọn trong Settings > General, hoặc để Owl theo ngôn ngữ của macOS.</sub>

## Cài đặt

Owl cần **macOS 27 trở lên** và máy Mac dùng **Apple silicon**.

1. Tải [**Owl.dmg**](https://github.com/minhtrii31/owl/releases/latest/download/Owl.dmg), mở ra và kéo Owl vào thư mục Ứng dụng.
2. Mở Owl. macOS báo không thể kiểm tra ứng dụng vì Owl chưa được Apple công chứng. Bấm **Xong**.
3. Mở **Cài đặt hệ thống > Quyền riêng tư & Bảo mật**, cuộn xuống thông báo về Owl và bấm **Vẫn mở**.

Từ phiên bản 1.1.0, Owl tự cập nhật được. Trong **Cài đặt > Owl**, bạn chọn bao lâu kiểm tra một lần và có để Owl tự cài hay không. Owl chỉ cài những bản có chữ ký của tác giả.

> [!TIP]
> Owl chạy được mà không cần quyền nào, nhưng khi đó macOS ẩn một số nơi. Hãy cấp **Quyền truy cập đầy đủ vào ổ đĩa** để Owl kiểm tra được mọi thứ. Từ phiên bản 1.1.2, quyền này được giữ nguyên sau mỗi lần cập nhật. Khi cập nhật từ bản cũ hơn, bạn cần xóa Owl khỏi danh sách rồi thêm lại một lần.

## Dòng lệnh

```console
$ alias owl="/Applications/Owl.app/Contents/MacOS/owl"
$ owl uninstall "Pixel Forge"          # xem những gì sẽ bị xóa
$ owl uninstall "Pixel Forge" --yes    # xóa thật
$ owl undo                             # đưa trở lại
$ owl optimize                         # máy có ổn không, và đang chạy những gì
```

Không có `--yes` thì không xóa gì, không có `--erase` thì không xóa vĩnh viễn. Thêm `--json` khi dùng trong script. Xem [hướng dẫn dòng lệnh](docs/cli.md) (tiếng Anh).

## An toàn

Mọi lần xóa đều qua một cổng kiểm soát duy nhất, chỉ cho phép những loại vị trí đã biết và từ chối tất cả phần còn lại: macOS, người dùng khác, mật khẩu, thư mục đám mây, thư viện ảnh và dữ liệu Git. Owl ghi lại từng bước trước khi thực hiện, nên thao tác bị gián đoạn vẫn hoàn tác hoặc làm tiếp được. Owl không cài bất cứ thứ gì chạy với quyền root.

Chi tiết có trong [How Owl keeps your files safe](docs/safety.md) (tiếng Anh). Nếu tìm thấy lỗ hổng, hãy [báo riêng cho chúng tôi](SECURITY.md).

## Tự build

Bạn chỉ cần Command Line Tools (`xcode-select --install`), không cần Xcode.

```sh
git clone https://github.com/minhtrii31/owl.git
cd owl
scripts/package.sh         # tạo dist/build.noindex/Owl.app
```

Lần chạy đầu tải Rust vào thư mục dự án và không thay đổi gì bên ngoài. Chi tiết có trong [Development](docs/development.md) (tiếng Anh).

## Đóng góp

Báo lỗi, ý tưởng, bản dịch và pull request đều được hoan nghênh. **Trợ giúp > Báo lỗi…** trong Owl điền sẵn biểu mẫu và cho bạn xem trước nội dung. Bạn có thể viết issue bằng tiếng Việt. [CONTRIBUTING.md](CONTRIBUTING.md) hướng dẫn cách bắt đầu.

## Lời cảm ơn

[Mole](https://github.com/tw93/Mole), [Stats](https://github.com/exelban/stats) và [Pearcleaner](https://github.com/alienator88/Pearcleaner) là nguồn cảm hứng về những gì một ứng dụng như thế này cần xử lý. Mã nguồn của Owl được viết từ đầu và không chứa mã của các dự án đó.

## Giấy phép

Copyright © 2026 minhtrii31. Owl là phần mềm tự do theo [Giấy phép Công cộng GNU](LICENSE), phiên bản 3 trở lên: bạn được dùng, sửa và chia sẻ, còn ai phát hành bản đã sửa thì phải công khai mã nguồn theo cùng giấy phép. Các bản đến 1.3.0 được phát hành theo giấy phép MIT.
