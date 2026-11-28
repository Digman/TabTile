# Third-party notices

TabTile is licensed under the Apache License 2.0 (see LICENSE and NOTICE). This file covers third-party work that comes with its own conditions: source code adapted from MIT-licensed projects, and the Slint library. The licenses of all other bundled Rust dependencies, which are permissive (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0 and similar), are listed in `THIRD-PARTY-LICENSES` in the release packages.

TabTile 以 Apache License 2.0 发布（见 LICENSE 与 NOTICE）。本文件列出带有自身条件的第三方内容：改编自 MIT 许可项目的源码，以及 Slint 库。其余随附的 Rust 依赖均为宽松许可（MIT、Apache-2.0、BSD、ISC、Zlib、Unicode-3.0 等），完整许可见发布包里的 `THIRD-PARTY-LICENSES`。

# Adapted source code / 改编的源码

TabTile includes source code adapted from the MIT-licensed projects below. Each notice applies to the parts listed under it.

TabTile 有部分源码改编自下列 MIT 许可的开源项目，各段声明适用于其下列出的部分。

## yabai

- Project: <https://github.com/asmvik/yabai>
- Used in `crates/platform/src/macos/private.rs`: the byte layout of the two synthetic event records sent by `focus_window`, and the value of `REMOTE_TOKEN_MAGIC`.
- 用于 `crates/platform/src/macos/private.rs`：`focus_window` 发送的两条合成事件记录的字节布局，以及 `REMOTE_TOKEN_MAGIC` 的取值。

```text
The MIT License (MIT)

Copyright (c) 2019 Åsmund Vikane

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Rectangle

- Project: <https://github.com/rxhanson/Rectangle>
- Used in `crates/core/src/config.rs`: the Windows default shortcut table in `default_bindings`; and in `crates/core/src/action.rs`: the list of layout actions.
- 用于 `crates/core/src/config.rs`：`default_bindings` 中的 Windows 默认快捷键表；以及 `crates/core/src/action.rs`：布局动作清单。

```text
MIT License

Copyright (c) 2019-2026 Ryan Hanson
Based on the Spectacle app, Copyright (c) 2017 Eric Czarny eczarny@gmail.com

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

# Libraries with additional conditions / 有附加条件的库

## Slint

- Project: <https://slint.dev/> (<https://github.com/slint-ui/slint>)
- Used as a library by the settings program (`crates/settings`), version 1.19. Slint is not covered by TabTile's license.
- Slint is offered under GPL-3.0-only, the Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0, or the Slint Software License. TabTile uses it under the Royalty-free License 2.0, which allows distributing Slint only as part of a desktop, mobile, or web application (not in embedded systems), on condition that the application shows the `AboutSlint` widget in an About screen reachable from its top-level menu, or shows the Slint attribution badge on a public web page. TabTile shows `AboutSlint` on the About page of its settings window, which opens from the menu bar or tray menu.
- If you distribute TabTile or a modified version, keep that attribution, or use Slint under one of its other licenses. The full license texts are in `THIRD-PARTY-LICENSES` in the release packages.
- 设置程序（`crates/settings`）以库的方式使用 Slint 1.19，Slint 不在 TabTile 的许可范围内。
- Slint 可按 GPL-3.0-only、Slint 免版税桌面/移动/网页应用许可 2.0 或 Slint 软件许可三者之一使用。TabTile 采用免版税许可 2.0：只能作为桌面、移动或网页应用的一部分分发（不得用于嵌入式系统），条件是在可从顶层菜单打开的“关于”界面显示 `AboutSlint` 组件，或在公开网页上显示 Slint 署名徽标。TabTile 在设置窗口的“关于”页（可从菜单栏或托盘菜单打开）显示 `AboutSlint`。
- 分发 TabTile 或其修改版时，请保留该署名，或改按 Slint 的其他许可使用。完整许可原文见发布包里的 `THIRD-PARTY-LICENSES`。
